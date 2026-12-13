//! Two-way sync between the local store and a 1Password account, in two
//! steps, each on a thread of its own from a [`Snapshot`]:
//!
//! [`plan`] only reads. Down: vaults whose content version moved since
//! the last sync are listed; items new or changed there (by update time
//! or archive state) are fetched fifty at a time; items gone there are
//! noted. 1Password doesn't let apps read archived items, so those are
//! never fetched: an item archived there is archived here from its
//! listing, and archived items never synced are left out (with a note).
//! A batch that fails is read again one item at a time, so one bad item
//! costs only itself. Up: items changed here are compared with 1Password's copies.
//! The result is every change either side would see, as [`Row`]s for
//! the person to review, and nothing has changed anywhere.
//!
//! Vaults made, renamed, described or deleted here are rows too ("Make
//! this vault in 1Password"), made first, so the items made in a new
//! vault go into it.
//!
//! [`apply`], once the person approves, makes exactly those changes: the
//! store's come back as [`Change`]s for [`crate::vault::Vault::apply`],
//! and 1Password's are sent (a changed item is put against the version
//! reviewed, so anything changed there meanwhile is refused, not
//! overwritten, and waits for the next review).

use std::collections::{HashMap, HashSet};

use onepassword::{Client, Item, ItemCategory, ItemCreateParams, ItemFieldType, ItemListFilter, ItemListFilterByState, ItemState, VaultCreateParams, VaultUpdateParams, fields, individual_items};

use crate::{
    store::describe,
    vault::{Change, Entry, Remote, Snapshot, Tombstone, Vault, VaultChange},
};

#[derive(Default)]
pub struct Report {
    pub changes: Vec<Change>,
    /// What failed, for the person; the rest still applies.
    pub problems: Vec<Problem>,
    pub received: usize,
    pub sent: usize,
}

/// One change the person approves, as they'd say it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// On this computer (else in 1Password).
    pub here: bool,
    pub what: What,
    pub title: String,
    pub category: onepassword::ItemCategory,
    pub vault: String,
    /// Which parts change, or why.
    pub detail: String,
    /// About a vault itself (its `title`), not an item.
    pub of_vault: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum What {
    Add,
    Change,
    Archive,
    Delete,
    /// Changed on both sides.
    Conflict,
}

impl Row {
    /// "Add to 1Password", "Delete from this computer", …
    pub fn action(&self) -> &'static str {
        if self.of_vault {
            return match self.what {
                What::Add => "Make this vault in 1Password",
                What::Delete => "Delete this vault from 1Password",
                _ => "Change this vault in 1Password",
            };
        }
        match (self.what, self.here) {
            (What::Add, true) => "Add to this computer",
            (What::Add, false) => "Add to 1Password",
            (What::Change, true) => "Change on this computer",
            (What::Change, false) => "Change in 1Password",
            (What::Archive, true) => "Archive on this computer",
            (What::Archive, false) => "Archive in 1Password",
            (What::Delete, true) => "Delete from this computer",
            (What::Delete, false) => "Delete from 1Password",
            (What::Conflict, _) => "Keep both",
        }
    }
}

/// Something a sync couldn't do, for the person: where, and why in
/// their words.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    /// The vault's name, or "" when it isn't about one.
    pub vault: String,
    /// The item's title, or None when it's about the whole vault.
    pub item: Option<String>,
    pub reason: String,
    /// Only something to know (left out on purpose), not a failure.
    pub note: bool,
}

impl Problem {
    pub fn error(vault: &str, item: Option<&str>, reason: impl Into<String>) -> Problem {
        Problem { vault: vault.into(), item: item.map(Into::into), reason: reason.into(), note: false }
    }
}

/// `list` in the order shown: by vault (those not in one last), then
/// failures before notes, then by item; repeats dropped.
pub fn grouped(mut list: Vec<Problem>) -> Vec<Problem> {
    list.sort_by(|a, b| {
        (a.vault.is_empty(), a.vault.to_lowercase(), a.note, a.item.is_some(), a.item.as_ref().map(|i| i.to_lowercase())).cmp(&(
            b.vault.is_empty(),
            b.vault.to_lowercase(),
            b.note,
            b.item.is_some(),
            b.item.as_ref().map(|i| i.to_lowercase()),
        ))
    });
    list.dedup();
    list
}

/// The problems as plain text, to copy.
pub fn as_text(list: &[Problem]) -> String {
    let mut out = String::new();
    let mut vault = None;
    for p in list {
        if vault != Some(&p.vault) {
            if vault.is_some() {
                out.push('\n');
            }
            out.push_str(if p.vault.is_empty() { "Not in a vault" } else { &p.vault });
            out.push('\n');
            vault = Some(&p.vault);
        }
        match &p.item {
            Some(item) => out.push_str(&format!("  {item}: {}\n", p.reason)),
            None => out.push_str(&format!("  {}\n", p.reason)),
        }
    }
    out
}

/// Why 1Password refused, as the person would put it.
pub fn reason(e: &onepassword::Error) -> String {
    let text = describe(e);
    let lower = text.to_lowercase();
    if lower.contains("permission") {
        olo_kit::words::tr("You don’t have permission to read it in 1Password.").to_string()
    } else if lower.contains("not in an active state") {
        olo_kit::words::tr("It’s archived in 1Password, which doesn’t let other apps read archived items.").to_string()
    } else if lower.contains("not found") {
        olo_kit::words::tr("It’s no longer in 1Password.").to_string()
    } else {
        let mut t = text;
        if let Some(first) = t.get(..1) {
            t = first.to_uppercase() + &t[1..];
        }
        if !t.ends_with('.') {
            t.push('.');
        }
        t
    }
}

/// What a sync would do; nothing is done until [`apply`].
pub struct Plan {
    /// Set by the store, so an approval is for the plan that was shown.
    pub id: u64,
    pub rows: Vec<Row>,
    /// Problems reading 1Password; what was read is still in the plan.
    pub problems: Vec<Problem>,
    parts: Vec<Part>,
}

/// One account's share of a plan.
struct Part {
    account: String,
    label: String,
    rows: Vec<Row>,
    problems: Vec<Problem>,
    down: Vec<Change>,
    up: Vec<Up>,
    /// Vault names by id, for problems found while applying.
    titles: HashMap<String, String>,
}

pub struct Prepared {
    plan: Plan,
    receipt: Option<crate::vault::receipt::Receipt>,
}

impl Prepared {
    pub fn send(self, socket: &str) -> Result<Report, String> {
        let report = apply(self.plan, socket)?;
        if let Some(receipt) = self.receipt
            && let Err(e) = receipt.write(&report.changes)
        {
            // The open worker can still record the report directly.
            // If it closed, the pending key signals a missing receipt.
            tracing::warn!(kind = ?e.kind(), "could not save the sync receipt");
        }
        Ok(report)
    }
}

impl Plan {
    pub fn prepare(self, vault: &mut Vault) -> onepassword::Result<Prepared> {
        let receipt = if self.parts.iter().any(|p| !p.up.is_empty()) { vault.prepare_send()? } else { None };
        Ok(Prepared { plan: self, receipt })
    }

    /// Whether it needs a review: anything an item or the person would
    /// notice (else it only records what was looked at).
    pub fn visible(&self) -> bool {
        !self.rows.is_empty()
    }
}

/// A change for 1Password.
enum Up {
    /// A vault made here (its local id), made before anything else.
    MakeVault {
        local: String,
        title: String,
        description: String,
    },
    EditVault {
        id: String,
        title: String,
        description: String,
    },
    DeleteVault {
        id: String,
        title: String,
    },
    Send {
        local_id: String,
        rev: u64,
        item: Box<Item>,
        vault: String,
        seen: Option<Remote>,
        archive: bool,
    },
    Delete {
        tomb: Tombstone,
        version: u32,
        title: String,
    },
}

/// Items asked for at once.
const BATCH: usize = 50;

fn params(item: &Item, vault: &str) -> ItemCreateParams {
    let mut p = ItemCreateParams::new(item.category, vault, item.title.clone());
    p.fields = fields::for_core(&item.fields);
    p.sections = item.sections.clone();
    p.notes = (!item.notes.is_empty()).then(|| item.notes.clone());
    p.tags = item.tags.clone();
    p.websites = item.websites.clone();
    p
}

/// Whether `item` has a field 1Password named but gave no value of (its
/// SDK's `Unsupported`: a card's expiry kept in a form it doesn't read).
fn has_unread(item: &Item) -> bool {
    item.fields.iter().any(|f| f.field_type == ItemFieldType::Unsupported && f.value.is_empty())
}

/// Each field of `items` (in vault `vault`) 1Password gave as
/// `Unsupported`, with no value, asked for by its secret reference
/// (`op://vault/item/field`), which 1Password answers: a card's expiry or
/// valid-from that reads as a month and year becomes one (`MonthYear`,
/// "MM/YYYY", as 1Password's own app shows it), any other keeps its
/// value as it came. Those it can't resolve stay as they were.
fn resolve_unread<'a>(c: &Client, vault: &str, items: impl Iterator<Item = &'a mut Item>) {
    let mut asked: Vec<(&'a mut Item, Vec<usize>)> = items
        .filter_map(|item| {
            let at: Vec<usize> = item.fields.iter().enumerate().filter(|(_, f)| f.field_type == ItemFieldType::Unsupported && f.value.is_empty()).map(|(i, _)| i).collect();
            (!at.is_empty()).then_some((item, at))
        })
        .collect();
    if asked.is_empty() {
        return;
    }
    let refs: Vec<String> = asked.iter().flat_map(|(item, at)| at.iter().map(|&i| format!("op://{vault}/{}/{}", item.id, item.fields[i].id))).collect();
    let answers: Vec<Option<String>> = match c.secrets().resolve_all(&refs) {
        Ok(mut r) => refs.iter().map(|k| r.individual_responses.remove(k).and_then(|r| r.content).map(|c| c.secret)).collect(),
        Err(e) => {
            tracing::info!("sync: resolving {} fields at once failed ({e}); one at a time", refs.len());
            refs.iter().map(|r| c.secrets().resolve(r).ok()).collect()
        }
    };
    let mut answers = answers.into_iter();
    for (item, at) in &mut asked {
        let card = item.category == ItemCategory::CreditCard;
        for &i in at.iter() {
            let Some(Some(value)) = answers.next() else { continue };
            let f = &mut item.fields[i];
            match fields::month_year(&value) {
                Some(my) if card && matches!(f.id.as_str(), "expiry" | "validFrom") => {
                    f.field_type = ItemFieldType::MonthYear;
                    f.value = my;
                    f.section_id.get_or_insert_with(String::new);
                }
                _ => f.value = value,
            }
        }
    }
}

fn client(account: &str, socket: &str) -> Result<Client, String> {
    Client::builder().desktop_app_integration(account).integration_info("Olo Passwords", env!("CARGO_PKG_VERSION")).desktop_socket(socket).build().map_err(|e| describe(&e))
}

/// The parts of an item that differ between `old` and `new`, named as
/// the person knows them (never their values).
pub fn differences(old: &Item, new: &Item) -> Vec<String> {
    let mut out = Vec::new();
    if old.title != new.title {
        out.push(format!("title (was “{}”)", old.title));
    }
    let name = |f: &onepassword::ItemField| if f.title.is_empty() { f.id.clone() } else { f.title.to_lowercase() };
    for f in &new.fields {
        match old.fields.iter().find(|o| o.id == f.id) {
            Some(o) if o.value == f.value && o.title == f.title && o.field_type == f.field_type => {}
            Some(_) => out.push(name(f)),
            None if f.value.is_empty() => {}
            None => out.push(format!("{} added", name(f))),
        }
    }
    for o in &old.fields {
        if !o.value.is_empty() && !new.fields.iter().any(|f| f.id == o.id) {
            out.push(format!("{} removed", name(o)));
        }
    }
    if old.websites.iter().map(|w| &w.url).ne(new.websites.iter().map(|w| &w.url)) {
        out.push("websites".into());
    }
    if old.notes != new.notes {
        out.push("notes".into());
    }
    if old.tags != new.tags {
        out.push("tags".into());
    }
    if old.category != new.category {
        out.push("kind".into());
    }
    out
}

fn changed(parts: &[String]) -> String {
    let mut text = parts.join(", ");
    if let Some(first) = text.get(..1) {
        text = first.to_uppercase() + &text[1..];
    }
    text
}

/// Work out what syncing each account (a snapshot each, the first
/// account first) through the 1Password app's `socket` would change, as
/// one plan. Reads only. An account that can't be reached is a problem;
/// Err: none could be.
pub fn plan(snaps: &[Snapshot], socket: &str) -> Result<Plan, String> {
    let mut plan = Plan { id: 0, rows: Vec::new(), problems: Vec::new(), parts: Vec::new() };
    let mut failed = None;
    for snap in snaps {
        match plan_account(snap, socket) {
            Ok(mut part) => {
                plan.rows.append(&mut part.rows);
                plan.problems.append(&mut part.problems);
                plan.parts.push(part);
            }
            Err(message) => {
                let name = if snap.label.is_empty() { snap.account.clone() } else { snap.label.clone() };
                plan.problems.push(Problem::error(&format!("{name} (account)"), None, olo_kit::tr!("Couldn’t sync this account. {}", message)));
                failed.get_or_insert(message);
            }
        }
    }
    match failed {
        Some(message) if plan.parts.is_empty() => Err(message),
        _ => Ok(plan),
    }
}

// Close may have cleared the store after the peer accepted an edit.
// Compare everything except the revision and times the peer assigns.
fn received(e: &Entry, item: &Item, state: ItemState) -> bool {
    let local = &e.item;
    e.dirty
        && e.remote.is_some()
        && e.state == state
        && local.id == item.id
        && local.vault_id == item.vault_id
        && local.title == item.title
        && local.category == item.category
        && local.fields == item.fields
        && local.sections == item.sections
        && local.notes == item.notes
        && local.tags == item.tags
        && local.websites == item.websites
        && local.files == item.files
        && local.document == item.document
}

/// [`plan`] for one account.
fn plan_account(snap: &Snapshot, socket: &str) -> Result<Part, String> {
    let c = client(&snap.account, socket)?;
    let vaults = c.vaults().list(None).map_err(|e| describe(&e))?;
    let mut p = Part { account: snap.account.clone(), label: snap.label.clone(), rows: Vec::new(), problems: Vec::new(), down: Vec::new(), up: Vec::new(), titles: HashMap::new() };
    // With several accounts, a vault is named with its account's.
    let name = |v: &onepassword::VaultOverview| if snap.label.is_empty() { v.title.clone() } else { format!("{} ({})", v.title, snap.label) };
    let title_of = |id: &str| -> String { vaults.iter().chain(&snap.vaults).find(|v| v.id == id).map(name).unwrap_or_default() };
    let row = |here, what, item: &Item, detail: String| Row { here, what, title: item.title.clone(), category: item.category, vault: title_of(&item.vault_id), detail, of_vault: false };
    let vault_row = |what, title: &str, detail: String| Row { here: false, what, title: title.to_owned(), category: ItemCategory::Unsupported, vault: snap.label.clone(), detail, of_vault: true };

    p.titles = vaults.iter().chain(&snap.vaults).map(|v| (v.id.clone(), name(v))).collect();
    p.down.push(Change::Vaults { account: snap.account.clone(), vaults: vaults.clone(), home: snap.home });
    let home = Vault::default_vault(&vaults).map(|v| v.id.clone());
    // Vaults made here to be made now (their items go into them), and
    // those deleted here (not read again: they're going).
    let mut made: HashSet<&str> = HashSet::new();
    let mut deleting: HashSet<&str> = HashSet::new();
    for change in &snap.vault_changes {
        let there = vaults.iter().find(|v| v.id == change.id());
        match change {
            VaultChange::Create { id, title, description } => {
                made.insert(id);
                p.rows.push(vault_row(What::Add, title, description.clone()));
                p.up.push(Up::MakeVault { local: id.clone(), title: title.clone(), description: description.clone() });
            }
            VaultChange::Edit { id, title, description } => {
                let Some(there) = there else { continue };
                let mut parts = Vec::new();
                if there.title != *title {
                    parts.push(format!("Renamed (was “{}”)", there.title));
                }
                if there.description != *description {
                    parts.push(if description.is_empty() { olo_kit::words::tr("Description removed").to_owned() } else { olo_kit::words::tr("New description").to_owned() });
                }
                if parts.is_empty() {
                    // Already as it is here.
                    p.down.push(Change::VaultEdited { id: id.clone(), title: title.clone(), description: description.clone() });
                    continue;
                }
                p.rows.push(vault_row(What::Change, title, parts.join(", ")));
                p.up.push(Up::EditVault { id: id.clone(), title: title.clone(), description: description.clone() });
            }
            VaultChange::Delete { id, title } => {
                deleting.insert(id);
                match there {
                    Some(there) => {
                        let n = there.active_item_count;
                        let detail = match n {
                            0 => String::new(),
                            n => olo_kit::words::count(n as u64, "Its 1 item too", "Its {n} items too"),
                        };
                        p.rows.push(vault_row(What::Delete, title, detail));
                        p.up.push(Up::DeleteVault { id: id.clone(), title: title.clone() });
                    }
                    // Gone there already.
                    None => p.down.push(Change::VaultDeleted { id: id.clone() }),
                }
            }
        }
    }
    let known: HashSet<&str> = vaults.iter().map(|v| v.id.as_str()).filter(|v| !deleting.contains(v)).chain(made.iter().copied()).collect();
    // Synced items whose vault is gone from 1Password go with it.
    for e in snap.entries.iter().filter(|e| e.remote.is_some() && !e.dirty && !known.contains(e.item.vault_id.as_str())) {
        p.rows.push(row(true, What::Delete, &e.item, olo_kit::words::tr("Its vault is gone from 1Password").into()));
    }
    let local: HashMap<&str, &Entry> = snap.entries.iter().map(|e| (e.item.id.as_str(), e)).collect();
    // Changed there this time: anything of ours for them waits for the
    // store to see both sides.
    let mut changed_there = HashSet::new();

    // Archived in 1Password: never read (it won't let apps), so changes
    // made here to these can't go up either.
    let mut archived_there = HashSet::new();
    let all = [ItemListFilter::ByState(ItemListFilterByState { active: true, archived: true })];
    // Items of ours with a field 1Password reported but wouldn't give the
    // value of (fetched before it was asked for by reference): read
    // again, once, whether or not their vault changed.
    let unread: HashSet<&str> = snap.entries.iter().filter(|e| e.remote.is_some() && !e.dirty && has_unread(&e.item)).map(|e| e.item.id.as_str()).collect();
    for v in vaults.iter().filter(|v| !deleting.contains(v.id.as_str())) {
        let again = snap.entries.iter().any(|e| e.item.vault_id == v.id && unread.contains(e.item.id.as_str()));
        if snap.synced.get(&v.id) == Some(&v.content_version) && !again {
            continue;
        }
        let list = match c.items().list(&v.id, &all) {
            Ok(l) => l,
            Err(e) => {
                p.problems.push(Problem::error(&title_of(&v.id), None, olo_kit::tr!("Couldn’t list its items. {}", reason(&e))));
                continue;
            }
        };
        let mut whole = true;
        let states: HashMap<&str, ItemState> = list.iter().map(|o| (o.id.as_str(), o.state)).collect();
        let mut stale = Vec::new();
        let mut left_out = 0;
        for o in &list {
            let mine = local.get(o.id.as_str());
            let seen = mine.and_then(|e| e.remote.as_ref());
            if seen.is_some_and(|seen| seen.updated_at == o.updated_at && seen.state == o.state) && !unread.contains(o.id.as_str()) {
                continue;
            }
            if o.state != ItemState::Archived {
                stale.push(o.id.clone());
                continue;
            }
            archived_there.insert(o.id.clone());
            match (mine, seen) {
                (None, _) => left_out += 1,
                // Archived there since: archive ours, as it was.
                (Some(e), Some(seen)) if seen.state != ItemState::Archived && !e.dirty => {
                    p.rows.push(row(true, What::Archive, &e.item, String::new()));
                    p.down.push(Change::Archived { id: o.id.clone(), updated_at: o.updated_at });
                }
                (Some(e), Some(seen)) if seen.state != ItemState::Archived => {
                    p.problems.push(Problem::error(&title_of(&v.id), Some(&e.item.title), "Archived in 1Password but changed here, so yours wasn’t sent. Restore it in 1Password to sync it."));
                }
                // Changed while archived: nothing to read.
                _ => {}
            }
        }
        if left_out > 0 {
            let n = olo_kit::words::count(left_out as u64, "1 archived item isn’t", "{n} archived items aren’t");
            p.problems.push(Problem { vault: title_of(&v.id), item: None, reason: olo_kit::tr!("{} copied: 1Password doesn’t let other apps read its archive.", n), note: true });
        }
        let titles: HashMap<&str, &str> = list.iter().map(|o| (o.id.as_str(), o.title.as_str())).collect();
        for ids in stale.chunks(BATCH) {
            let mut got = match c.items().get_all(&v.id, ids) {
                Ok(resp) => individual_items(resp),
                Err(e) => {
                    tracing::info!("sync: reading {} at once failed ({e}); one at a time", ids.len());
                    HashMap::new()
                }
            };
            resolve_unread(&c, &v.id, got.values_mut());
            // Any the batch didn't bring, one by one: only a bad one is lost.
            for id in ids.iter().filter(|id| !got.contains_key(*id)).cloned().collect::<Vec<_>>() {
                match c.items().get(&v.id, &id) {
                    Ok(mut item) => {
                        resolve_unread(&c, &v.id, std::iter::once(&mut item));
                        got.insert(id, item);
                    }
                    Err(e) => {
                        whole = false;
                        let title = titles.get(id.as_str()).copied().unwrap_or("An item");
                        p.problems.push(Problem::error(&title_of(&v.id), Some(title), reason(&e)));
                    }
                }
            }
            for id in ids {
                let Some(item) = got.remove(id) else { continue };
                changed_there.insert(id.clone());
                let state = states.get(id.as_str()).copied().unwrap_or(ItemState::Active);
                match local.get(id.as_str()) {
                    None => p.rows.push(row(true, What::Add, &item, String::new())),
                    Some(e) if received(e, &item, state) => {
                        p.down.push(Change::Pushed { local_id: id.clone(), rev: e.rev, item: Box::new(item), state });
                        continue;
                    }
                    Some(e) if e.dirty && e.remote.as_ref().is_some_and(|r| r.version != item.version) => {
                        let detail = olo_kit::tr!("Changed both here and in 1Password: 1Password’s version replaces it here, and yours is kept as “{} (conflict)”", e.item.title);
                        p.rows.push(row(true, What::Conflict, &item, detail));
                    }
                    // Only ours changed; it goes up next time.
                    Some(e) if e.dirty => {}
                    Some(e) => {
                        let mut parts = differences(&e.item, &item);
                        if state != e.state {
                            parts.push(olo_kit::words::tr("out of the archive").into());
                        }
                        if !parts.is_empty() {
                            p.rows.push(row(true, What::Change, &item, changed(&parts)));
                        }
                    }
                }
                p.down.push(Change::Fetched { item: Box::new(item), state });
            }
        }
        for e in snap.entries.iter().filter(|e| e.remote.is_some() && e.item.vault_id == v.id) {
            if !states.contains_key(e.item.id.as_str()) {
                if e.dirty {
                    p.rows.push(row(true, What::Conflict, &e.item, olo_kit::words::tr("Deleted in 1Password but changed here: kept here, to be added back").into()));
                } else {
                    p.rows.push(row(true, What::Delete, &e.item, olo_kit::words::tr("Deleted in 1Password").into()));
                }
                p.down.push(Change::Gone { id: e.item.id.clone() });
            }
        }
        // Only a vault read whole needn't be listed again.
        if whole {
            p.down.push(Change::Listed { vault: v.id.clone(), content_version: v.content_version });
        }
    }

    // Up: 1Password's copies of our changed items, to compare.
    let dirty: Vec<&Entry> = snap.entries.iter().filter(|e| e.dirty && !changed_there.contains(&e.item.id) && !archived_there.contains(&e.item.id)).collect();
    let mut theirs: HashMap<String, Item> = HashMap::new();
    let mut by_vault: HashMap<&str, Vec<String>> = HashMap::new();
    for e in dirty.iter().filter(|e| e.remote.is_some() && known.contains(e.item.vault_id.as_str())) {
        by_vault.entry(e.item.vault_id.as_str()).or_default().push(e.item.id.clone());
    }
    for (vault, ids) in by_vault {
        for ids in ids.chunks(BATCH) {
            match c.items().get_all(vault, ids) {
                Ok(resp) => {
                    let mut got = individual_items(resp);
                    resolve_unread(&c, vault, got.values_mut());
                    theirs.extend(got);
                }
                // Those missing are reported below, item by item.
                Err(e) => tracing::info!("sync: reading {} at once failed ({e})", ids.len()),
            }
        }
    }
    for e in dirty {
        let vault = if known.contains(e.item.vault_id.as_str()) { Some(e.item.vault_id.clone()) } else { home.clone() };
        let Some(vault) = vault else {
            p.problems.push(Problem::error("", Some(&e.item.title), "It has no vault to go to in 1Password, so it wasn’t sent."));
            continue;
        };
        // What 1Password would refuse isn't offered: the person hears why.
        let out = fields::for_core(&e.item.fields);
        if let Err(why) = fields::check(e.item.category, &out, &e.item.sections, &e.item.tags, &e.item.websites) {
            let why = olo_kit::tr!("1Password won’t take it, so it wasn’t sent. {} Change it here and sync again.", why.explain());
            p.problems.push(Problem::error(&title_of(&vault), Some(&e.item.title), why));
            continue;
        }
        let archive = e.state == ItemState::Archived;
        // A synced item whose vault is gone goes to the default one, new.
        let seen = if known.contains(e.item.vault_id.as_str()) { e.remote.clone() } else { None };
        let mut shown = e.item.clone();
        shown.vault_id = vault.clone();
        match &seen {
            None => {
                let detail = if archive { olo_kit::words::tr("In the archive").into() } else { String::new() };
                p.rows.push(row(false, What::Add, &shown, detail));
            }
            Some(seen) => {
                let there = match theirs.remove(&e.item.id) {
                    Some(there) => there,
                    None => match c.items().get(&e.item.vault_id, &e.item.id) {
                        Ok(mut there) => {
                            resolve_unread(&c, &e.item.vault_id, std::iter::once(&mut there));
                            there
                        }
                        Err(err) => {
                            let why = olo_kit::tr!("Couldn’t read 1Password’s copy to compare, so yours wasn’t sent. {}", reason(&err));
                            p.problems.push(Problem::error(&title_of(&e.item.vault_id), Some(&e.item.title), why));
                            continue;
                        }
                    },
                };
                if received(e, &there, seen.state) {
                    p.down.push(Change::Pushed { local_id: e.item.id.clone(), rev: e.rev, item: Box::new(there), state: seen.state });
                    continue;
                }
                if there.version != seen.version {
                    // Changed there after all: as for a conflict found above.
                    let detail = olo_kit::tr!("Changed both here and in 1Password: 1Password’s version replaces it here, and yours is kept as “{} (conflict)”", e.item.title);
                    p.rows.push(row(true, What::Conflict, &there, detail));
                    p.down.push(Change::Fetched { item: Box::new(there), state: seen.state });
                    continue;
                }
                // As it will be sent (an older store's 202908 is 08/2029).
                let parts = differences(&there, &Item { fields: out, ..e.item.clone() });
                if archive && seen.state != ItemState::Archived {
                    p.rows.push(row(false, What::Archive, &shown, changed(&parts)));
                } else if !parts.is_empty() {
                    p.rows.push(row(false, What::Change, &shown, changed(&parts)));
                }
            }
        }
        p.up.push(Up::Send { local_id: e.item.id.clone(), rev: e.rev, item: Box::new(e.item.clone()), vault, seen, archive });
    }

    for t in &snap.tombstones {
        match c.items().get(&t.vault, &t.id) {
            Ok(item) => {
                p.rows.push(row(false, What::Delete, &item, String::new()));
                p.up.push(Up::Delete { tomb: t.clone(), version: item.version, title: item.title });
            }
            // Already gone there (or its vault is): nothing to do.
            Err(_) => p.down.push(Change::Buried(t.clone())),
        }
    }
    // Files attached to items (and Document items' files), kept here,
    // sealed, to be listed and saved without 1Password: each fetched once,
    // as its item comes or, for one from before files were kept, at the
    // next sync (Ben, 2026-11-22, of an SSH key's two files: "olo
    // passwords should show/have/sync all the same stuff as 1p"). Read
    // only, as a plan is; kept when it's applied.
    let mut wanted: Vec<(String, String, onepassword::FileAttributes)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let fetched = p.down.iter().filter_map(|c| match c {
        Change::Fetched { item, .. } => Some(item.as_ref()),
        _ => None,
    });
    for item in fetched.chain(snap.entries.iter().filter(|e| e.remote.is_some()).map(|e| &e.item)) {
        for attrs in item.files.iter().map(|f| &f.attributes).chain(item.document.as_ref()) {
            if !snap.kept_files.contains(&attrs.id) && seen.insert(attrs.id.clone()) {
                wanted.push((item.vault_id.clone(), item.id.clone(), attrs.clone()));
            }
        }
    }
    for (vault, item, attrs) in wanted {
        if attrs.size as usize > MAX_FILE {
            tracing::info!("not keeping file {} ({} bytes): larger than {MAX_FILE}", attrs.id, attrs.size);
            continue;
        }
        match c.items().files().read(&vault, &item, &attrs) {
            Ok(content) => p.down.push(Change::FileKept { id: attrs.id.clone(), content: crate::vault::Kept(zeroize::Zeroizing::new(content)) }),
            Err(e) => p.problems.push(Problem::error(&title_of(&vault), None, olo_kit::tr!("Couldn’t fetch the file “{}”. {}", attrs.name, reason(&e)))),
        }
    }
    Ok(p)
}

/// The largest file kept here (a document can be larger: it stays in
/// 1Password alone).
const MAX_FILE: usize = 64 << 20;

/// Whether 1Password refused a change because the item changed there
/// since the version it was put against.
fn conflict(e: &onepassword::Error) -> bool {
    let text = e.to_string().to_lowercase();
    text.contains("incorrect item version") || text.contains("conflict")
}

/// Make the changes in `plan` (approved): returns what the store is to
/// record. An account that can't be reached now is a problem (what was
/// read from it still applies).
pub fn apply(plan: Plan, socket: &str) -> Result<Report, String> {
    let mut r = Report { received: plan.rows.iter().filter(|r| r.here).count(), problems: plan.problems, ..Default::default() };
    for part in plan.parts {
        r.changes.extend(part.down);
        if part.up.is_empty() {
            continue;
        }
        let c = match client(&part.account, socket) {
            Ok(c) => c,
            Err(message) => {
                let name = if part.label.is_empty() { part.account.clone() } else { part.label.clone() };
                r.problems.push(Problem::error(&format!("{name} (account)"), None, olo_kit::tr!("Couldn’t send this account’s changes. {}", message)));
                continue;
            }
        };
        let titles = part.titles;
        let title_of = |id: &str| titles.get(id).cloned().unwrap_or_default();
        // Vaults made here, made first: their items go into them.
        let mut ids: HashMap<String, String> = HashMap::new();
        let mut unmade: HashSet<String> = HashSet::new();
        let (vault_ups, item_ups): (Vec<Up>, Vec<Up>) = part.up.into_iter().partition(|u| matches!(u, Up::MakeVault { .. }));
        for up in vault_ups {
            let Up::MakeVault { local, title, description } = up else { continue };
            let params = VaultCreateParams { title: title.clone(), description: (!description.is_empty()).then(|| description.clone()), allow_admins_access: None };
            match c.vaults().create(&params) {
                Ok(made) => {
                    let overview = c.vaults().get_overview(&made.id).unwrap_or_else(|_| onepassword::VaultOverview {
                        id: made.id.clone(),
                        title: made.title.clone(),
                        description: made.description.clone(),
                        vault_type: made.vault_type,
                        active_item_count: 0,
                        content_version: made.content_version,
                        attribute_version: made.attribute_version,
                        created_at: chrono::Utc::now(),
                        updated_at: chrono::Utc::now(),
                    });
                    ids.insert(local.clone(), overview.id.clone());
                    r.changes.push(Change::VaultMade { account: part.account.clone(), local, vault: overview, title, description });
                    r.sent += 1;
                }
                Err(err) => {
                    r.problems.push(Problem::error(&title, None, olo_kit::tr!("Couldn’t make this vault in 1Password, so its items weren’t sent either. {}", reason(&err))));
                    unmade.insert(local);
                }
            }
        }
        for up in item_ups {
            match up {
                Up::MakeVault { .. } => {}
                Up::EditVault { id, title, description } => {
                    let params = VaultUpdateParams { title: Some(title.clone()), description: Some(description.clone()) };
                    match c.vaults().update(&id, &params) {
                        Ok(_) => {
                            r.changes.push(Change::VaultEdited { id, title, description });
                            r.sent += 1;
                        }
                        Err(err) => r.problems.push(Problem::error(&title, None, olo_kit::tr!("Couldn’t change this vault in 1Password. {}", reason(&err)))),
                    }
                }
                Up::DeleteVault { id, title } => match c.vaults().delete(&id) {
                    Ok(()) => {
                        r.changes.push(Change::VaultDeleted { id });
                        r.sent += 1;
                    }
                    Err(err) => r.problems.push(Problem::error(&title, None, olo_kit::tr!("Couldn’t delete this vault from 1Password. {}", reason(&err)))),
                },
                Up::Send { local_id, rev, item, vault, seen, archive } => {
                    // (Into a vault made just now, by its id there.)
                    if unmade.contains(&vault) {
                        continue;
                    }
                    let vault = ids.get(&vault).cloned().unwrap_or(vault);
                    let sent = match &seen {
                        None => c.items().create(&params(&item, &vault)),
                        Some(seen) => {
                            let mut item = (*item).clone();
                            item.version = seen.version;
                            item.fields = fields::for_core(&item.fields);
                            c.items().put(&item)
                        }
                    };
                    let sent = match sent {
                        Ok(i) => i,
                        Err(err) if seen.is_some() && conflict(&err) => {
                            tracing::info!("sync: put refused: {err}");
                            r.problems.push(Problem::error(&title_of(&vault), Some(&item.title), "Changed in 1Password after you reviewed it, so yours wasn’t sent. Sync again to review it."));
                            continue;
                        }
                        Err(err) => {
                            r.problems.push(Problem::error(&title_of(&vault), Some(&item.title), olo_kit::tr!("Couldn’t send it. {}", reason(&err))));
                            continue;
                        }
                    };
                    let mut state = ItemState::Active;
                    if archive {
                        match c.items().archive(&sent.vault_id, &sent.id) {
                            Ok(()) => state = ItemState::Archived,
                            Err(err) => r.problems.push(Problem::error(&title_of(&vault), Some(&item.title), olo_kit::tr!("Couldn’t archive it. {}", reason(&err)))),
                        }
                    }
                    r.changes.push(Change::Pushed { local_id, rev, item: Box::new(sent), state });
                    r.sent += 1;
                }
                Up::Delete { tomb, version, title } => {
                    match c.items().get(&tomb.vault, &tomb.id) {
                        Ok(now) if now.version != version => {
                            r.problems.push(Problem::error(&title_of(&tomb.vault), Some(&title), "Changed in 1Password after you reviewed it, so it wasn’t deleted there. Sync again to review it."));
                            continue;
                        }
                        Ok(_) => {
                            if let Err(err) = c.items().delete(&tomb.vault, &tomb.id) {
                                r.problems.push(Problem::error(&title_of(&tomb.vault), Some(&title), olo_kit::tr!("Couldn’t delete it in 1Password. {}", reason(&err))));
                                continue;
                            }
                        }
                        // Gone already.
                        Err(_) => {}
                    }
                    r.changes.push(Change::Buried(tomb));
                    r.sent += 1;
                }
            }
        }
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use onepassword::{
        Client, ItemCategory, ItemListFilter, ItemListFilterByState, ItemState,
        fake::{Fake, sample},
    };

    use crate::vault::Vault;

    const ACCOUNT: &str = "Sync Test";

    struct World {
        _fake: Fake,
        socket: String,
        client: Client,
        vault: Vault,
        _dir: crate::test_dir::TestDir,
    }

    fn world(name: &str) -> World {
        world_with(name, sample(ACCOUNT))
    }

    fn world_with(name: &str, data: onepassword::fake::FakeAccount) -> World {
        let socket = format!("olo-passwords-sync-{}-{name}", std::process::id());
        let fake = Fake::start(&socket, data).unwrap();
        let client = Client::builder().desktop_app_integration(ACCOUNT).integration_info("test", "1").desktop_socket(&socket).build().unwrap();
        let dir = crate::test_dir::TestDir::new(&format!("sync-test-{name}"));
        let vault = Vault::open_at(dir.join("passwords.vault"), Some(&dir.join("key"))).unwrap();
        World { _fake: fake, socket, client, vault, _dir: dir }
    }

    impl World {
        /// One sync; returns (received, sent).
        fn sync(&mut self) -> (usize, usize) {
            let plan = self.plan();
            let r = super::apply(plan, &self.socket).unwrap();
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            self.vault.apply(r.changes).unwrap();
            (r.received, r.sent)
        }

        fn plan(&self) -> super::Plan {
            let snap = self.vault.snapshot(ACCOUNT, true);
            let plan = super::plan(&[snap], &self.socket).unwrap();
            assert!(plan.problems.is_empty(), "{:?}", plan.problems);
            plan
        }

        fn local(&self, title: &str) -> Option<onepassword::Item> {
            self.vault.data.entries.iter().find(|e| e.item.title == title).map(|e| e.item.clone())
        }

        /// Titles and states in 1Password, sorted.
        fn remote(&self) -> Vec<(String, ItemState)> {
            let all = [ItemListFilter::ByState(ItemListFilterByState { active: true, archived: true })];
            let mut out: Vec<(String, ItemState)> = Vec::new();
            for v in self.client.vaults().list(None).unwrap() {
                // (Skipping any the account can't list.)
                out.extend(self.client.items().list(&v.id, &all).unwrap_or_default().into_iter().map(|o| (o.title, o.state)));
            }
            out.sort_by(|a, b| a.0.cmp(&b.0));
            out
        }

        fn local_titles(&self) -> Vec<(String, ItemState)> {
            let mut out: Vec<(String, ItemState)> = self.vault.data.entries.iter().map(|e| (e.item.title.clone(), e.state)).collect();
            out.sort_by(|a, b| a.0.cmp(&b.0));
            out
        }
    }

    /// A file attached to an item in 1Password is kept here at the next
    /// sync, sealed (not its bytes on disk), and read back whole; fetched
    /// once; and gone from here when its item no longer has it.
    #[test]
    fn an_items_files_are_kept_here() {
        let mut w = world("files");
        let personal = w.client.vaults().list(None).unwrap().into_iter().find(|v| v.title == "Personal").unwrap().id;
        let key = b"-----BEGIN OPENSSH PRIVATE KEY-----\nnot really\n-----END OPENSSH PRIVATE KEY-----\n".to_vec();
        let mut p = onepassword::ItemCreateParams::new(ItemCategory::SshKey, personal.clone(), "Deploy");
        p.files = vec![onepassword::FileCreateParams { name: "id_ed25519".into(), content: key.clone(), section_id: "add more".into(), field_id: "f1".into() }];
        let made = w.client.items().create(&p).unwrap();
        let id = made.files[0].attributes.id.clone();
        w.sync();
        assert_eq!(w.vault.file(&id).as_deref().map(|c| c.as_slice()), Some(key.as_slice()));
        let on_disk = std::fs::read(w._dir.join("passwords-files").join(&id)).unwrap();
        assert!(!on_disk.windows(10).any(|x| x == b"not really"), "sealed");
        // Kept: not fetched again.
        let plan = w.plan();
        assert!(!plan.parts.iter().flat_map(|p| &p.down).any(|c| matches!(c, crate::vault::Change::FileKept { .. })));
        // Taken off in 1Password: gone from here at the next sync.
        let mut there = w.client.items().get(&personal, &made.id).unwrap();
        there.files.clear();
        w.client.items().put(&there).unwrap();
        w.sync();
        assert!(w.vault.file(&id).is_none());
        assert!(w.vault.kept_files().is_empty());
    }

    /// A vault made here is made in 1Password at the next sync, reviewed
    /// first ("Make this vault in 1Password"), its item made in it after;
    /// renamed and described here, it changes there; deleted here, it
    /// goes there too, with its items (Ben, 2026-11-14: "olo passwords
    /// should support creating/managing new vaults").
    #[test]
    fn vaults_made_renamed_and_deleted_here() {
        let mut w = world("vaults");
        w.sync();
        let made = w.vault.create_vault("  Work ", "For the office").unwrap();
        assert!(made.id.starts_with(crate::vault::LOCAL) && made.title == "Work");
        let mut p = onepassword::ItemCreateParams::new(ItemCategory::Login, made.id.clone(), "Office Wi-Fi");
        p.fields = vec![onepassword::ItemField::new("password", "password", onepassword::ItemFieldType::Concealed, "wifi-pass")];
        w.vault.create(&p).unwrap();
        assert_eq!(w.vault.pending(), 2, "the vault and its item");
        let plan = w.plan();
        let actions: Vec<(String, &str, String)> = plan.rows.iter().map(|r| (r.title.clone(), r.action(), r.detail.clone())).collect();
        assert!(actions.contains(&("Work".into(), "Make this vault in 1Password", "For the office".into())), "{actions:?}");
        assert!(actions.iter().any(|(t, a, _)| t == "Office Wi-Fi" && *a == "Add to 1Password"), "{actions:?}");
        let r = super::apply(plan, &w.socket).unwrap();
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        w.vault.apply(r.changes).unwrap();
        assert_eq!(w.vault.pending(), 0);
        let there = w.client.vaults().list(None).unwrap().into_iter().find(|v| v.title == "Work").expect("made in 1Password");
        assert_eq!(there.description, "For the office");
        let mine = w.vault.data.vaults.iter().find(|v| v.title == "Work").unwrap();
        assert_eq!(mine.id, there.id, "known by 1Password's id here now");
        let item = w.local("Office Wi-Fi").unwrap();
        assert_eq!(item.vault_id, there.id);
        assert_eq!(w.client.items().get(&there.id, &item.id).unwrap().password(), Some("wifi-pass"));
        assert_eq!(w.sync(), (0, 0), "nothing more to do");

        // Renamed and described: there too; until then, the name here.
        w.vault.edit_vault(&there.id, "Office", "").unwrap();
        let plan = w.plan();
        assert_eq!(
            plan.rows.iter().map(|r| (r.title.as_str(), r.action(), r.detail.as_str())).collect::<Vec<_>>(),
            [("Office", "Change this vault in 1Password", "Renamed (was “Work”), Description removed")]
        );
        let r = super::apply(plan, &w.socket).unwrap();
        w.vault.apply(r.changes).unwrap();
        let now = w.client.vaults().get_overview(&there.id).unwrap();
        assert_eq!((now.title.as_str(), now.description.as_str()), ("Office", ""));
        assert!(w.vault.data.vault_changes.is_empty());
        assert_eq!(w.vault.data.vaults.iter().find(|v| v.id == there.id).unwrap().title, "Office");

        // Deleted: its item with it, here now, there at the sync.
        assert_eq!(w.vault.delete_vault(&there.id).unwrap(), 1);
        assert!(w.local("Office Wi-Fi").is_none());
        let plan = w.plan();
        assert_eq!(plan.rows.iter().map(|r| (r.title.as_str(), r.action(), r.detail.as_str())).collect::<Vec<_>>(), [("Office", "Delete this vault from 1Password", "Its 1 item too")]);
        let r = super::apply(plan, &w.socket).unwrap();
        w.vault.apply(r.changes).unwrap();
        assert!(w.client.vaults().list(None).unwrap().iter().all(|v| v.id != there.id), "gone from 1Password");
        assert!(w.vault.data.vaults.iter().all(|v| v.id != there.id) && w.vault.data.vault_changes.is_empty());
        assert_eq!(w.sync(), (0, 0));
        // 1Password's own vaults aren't deleted.
        let personal = w.vault.data.vaults.iter().find(|v| v.vault_type != onepassword::VaultType::UserCreated).unwrap().id.clone();
        assert!(w.vault.delete_vault(&personal).is_err());
    }

    /// A vault made here and deleted again before any sync never reaches
    /// 1Password; one made before any account goes to the first account
    /// at its first sync, with its items.
    #[test]
    fn vaults_made_here_before_a_sync() {
        let mut w = world("vaults-before");
        let gone = w.vault.create_vault("Scratch", "").unwrap();
        w.vault.delete_vault(&gone.id).unwrap();
        let kept = w.vault.create_vault("Family", "").unwrap();
        let p = onepassword::ItemCreateParams::new(ItemCategory::SecureNote, kept.id.clone(), "Wi-Fi at home");
        w.vault.create(&p).unwrap();
        w.sync();
        let titles: Vec<String> = w.client.vaults().list(None).unwrap().into_iter().map(|v| v.title).collect();
        assert!(titles.contains(&"Family".to_owned()) && !titles.contains(&"Scratch".to_owned()), "{titles:?}");
        let family = w.vault.data.vaults.iter().find(|v| v.title == "Family").unwrap();
        assert_eq!(w.local("Wi-Fi at home").unwrap().vault_id, family.id);
        assert!(!family.id.starts_with(crate::vault::LOCAL));
    }

    #[test]
    fn both_ways() {
        let mut w = world("both");
        // Brought in whole, then nothing more to do.
        let (received, sent) = w.sync();
        assert_eq!((received, sent), (w.remote().len(), 0));
        assert_eq!(w.local_titles(), w.remote());
        assert_eq!(w.sync(), (0, 0), "unchanged vaults aren't read again");

        // Changes here go there: an edit, a new item, an archive, a deletion.
        let mut github = w.local("GitHub").unwrap();
        github.title = "GitHub (work)".into();
        w.vault.put(&github).unwrap();
        let personal = github.vault_id.clone();
        let mut p = onepassword::ItemCreateParams::new(ItemCategory::Login, personal.clone(), "Made here");
        p.fields = vec![onepassword::ItemField::new("password", "password", onepassword::ItemFieldType::Concealed, "s3cret")];
        w.vault.create(&p).unwrap();
        let streaming = w.local("Streaming").unwrap();
        w.vault.archive(&streaming.vault_id, &streaming.id).unwrap();
        let mail = w.local("Example Mail").unwrap();
        w.vault.delete(&mail.vault_id, &mail.id).unwrap();
        assert_eq!(w.vault.pending(), 4);
        let (_, sent) = w.sync();
        assert_eq!(sent, 4);
        assert_eq!(w.vault.pending(), 0);
        let remote = w.remote();
        assert!(remote.contains(&("GitHub (work)".into(), ItemState::Active)));
        assert!(remote.contains(&("Made here".into(), ItemState::Active)));
        assert!(remote.contains(&("Streaming".into(), ItemState::Archived)));
        assert!(!remote.iter().any(|(t, _)| t == "Example Mail"));
        // The new item now has 1Password's id, and its secret got there.
        let made = w.local("Made here").unwrap();
        assert_eq!(w.client.items().get(&personal, &made.id).unwrap().password(), Some("s3cret"));
        assert_eq!(w.local_titles(), w.remote());

        // Changes there come here.
        let mut theirs = w.client.items().get(&personal, &made.id).unwrap();
        theirs.title = "Changed there".into();
        w.client.items().put(&theirs).unwrap();
        w.sync();
        assert!(w.local("Changed there").is_some());
        assert_eq!(w.local_titles(), w.remote());

        // Both sides: theirs in place, ours kept as a copy, which goes up.
        let mut here = w.local("Changed there").unwrap();
        here.title = "Ours".into();
        w.vault.put(&here).unwrap();
        let mut there = w.client.items().get(&personal, &made.id).unwrap();
        there.title = "Theirs".into();
        w.client.items().put(&there).unwrap();
        w.sync();
        assert!(w.local("Theirs").is_some());
        assert!(w.local("Ours (conflict)").is_some());
        w.sync();
        assert!(w.remote().contains(&("Ours (conflict)".into(), ItemState::Active)));
        assert_eq!(w.local_titles(), w.remote());
        assert_eq!(w.vault.pending(), 0);
    }

    /// Every kind of value goes there in the form 1Password takes (the
    /// stand-in refuses others, as the real core does) and comes back
    /// the same: a card's expiry, kept the old way (202908) or typed as
    /// people write it, dates, addresses by their parts; what it would
    /// refuse anyway isn't sent, and says why.
    #[test]
    fn every_kind_of_value_goes_over() {
        use onepassword::{AddressFieldDetails, ItemField, ItemFieldDetails, ItemFieldType, fields};
        let mut w = world("values");
        w.sync();

        // A card from 1Password: its expiry as 1Password has it.
        let card = w.local("Travel Visa").unwrap();
        assert_eq!(card.field("expiry").unwrap().value, "08/2029");
        // Changed here as people write it, and one kept by an older
        // Passwords as `op` writes it (straight into the store).
        let mut changed = card.clone();
        changed.field_mut("expiry").unwrap().value = "12/31".into();
        changed.fields.push(ItemField::new("validFrom", "valid from", ItemFieldType::MonthYear, ""));
        w.vault.put(&changed).unwrap();
        assert_eq!(w.local("Travel Visa").unwrap().field("expiry").unwrap().value, "12/2031");
        let mut p = onepassword::ItemCreateParams::new(ItemCategory::CreditCard, card.vault_id.clone(), "Old Card");
        p.fields = vec![ItemField::new("expiry", "expiry date", ItemFieldType::MonthYear, "202908")];
        let old = w.vault.create(&p).unwrap();
        w.vault.data.entries.iter_mut().find(|e| e.item.id == old.id).unwrap().item.fields[0].value = "202908".into();

        // An identity's date and address, changed by their parts.
        let mut person = w.local("Jane Doe").unwrap();
        person.field_mut("birthdate").unwrap().value = "1990/4/13".into();
        let address = person.field_mut("address").unwrap();
        let mut parts = fields::address(address);
        parts.city = "Salem".into();
        address.details = Some(ItemFieldDetails::Address(Some(parts)));
        w.vault.put(&person).unwrap();

        // A tag 1Password won't take: not sent, and said why.
        let mut tagged = w.local("Build box").unwrap();
        tagged.tags = vec!["café".into()];
        w.vault.put(&tagged).unwrap();
        let snap = w.vault.snapshot(ACCOUNT, true);
        let plan = super::plan(&[snap], &w.socket).unwrap();
        assert!(!plan.rows.iter().any(|r| r.title == "Build box"), "not offered");
        assert!(plan.problems.iter().any(|e| e.item.as_deref() == Some("Build box") && e.reason.contains("tags in plain letters")), "{:?}", plan.problems);
        let r = super::apply(plan, &w.socket).unwrap();
        assert!(r.problems.iter().all(|e| e.item.as_deref() == Some("Build box")), "{:?}", r.problems);
        w.vault.apply(r.changes).unwrap();
        assert_eq!(w.vault.pending(), 1, "only the refused one waits");

        let there = |title: &str| {
            let local = w.local(title).unwrap();
            w.client.items().get(&local.vault_id, &local.id).unwrap()
        };
        let card = there("Travel Visa");
        assert_eq!(card.field("expiry").unwrap().value, "12/2031");
        assert!(card.field("validFrom").is_none(), "an empty month isn't sent");
        assert_eq!(there("Old Card").field("expiry").unwrap().value, "08/2029");
        let person = there("Jane Doe");
        assert_eq!(person.field("birthdate").unwrap().value, "1990-04-13");
        assert_eq!(
            person.field("address").unwrap().details,
            Some(ItemFieldDetails::Address(Some(AddressFieldDetails { street: "12 Birch Lane".into(), city: "Salem".into(), state: "OR".into(), zip: "97201".into(), country: "us".into() })))
        );
        // And here as there.
        assert_eq!(w.local("Old Card").unwrap().field("expiry").unwrap().value, "08/2029");
        assert_eq!(w.local("Jane Doe").unwrap().field("address").unwrap().details, person.field("address").unwrap().details);
    }

    /// A card whose expiry 1Password's SDK won't give (its `Unsupported`,
    /// no value: an older card's, as one of Ben's): its secret reference
    /// is asked, and it comes as a month and year. One synced before that
    /// (its expiry empty here) is read again, its vault unchanged.
    #[test]
    fn a_card_expiry_1password_wont_give_is_asked_for() {
        use onepassword::{ItemField, ItemFieldType};
        let mut data = sample(ACCOUNT);
        let vid = data.vaults.iter().find(|v| v.items.iter().any(|i| i.title == "Travel Visa")).unwrap().vault.id.clone();
        let card = data.vaults.iter_mut().flat_map(|v| v.items.iter_mut()).find(|i| i.title == "Travel Visa").unwrap();
        let expiry = card.fields.iter_mut().find(|f| f.id == "expiry").unwrap();
        *expiry = ItemField::new("expiry", "expiry date", ItemFieldType::Unsupported, "203108");
        let mut w = world_with("unread", data);
        // As 1Password gives it.
        let there = w.client.items().list(&vid, &[]).unwrap();
        let id = there.iter().find(|o| o.title == "Travel Visa").unwrap().id.clone();
        let raw = w.client.items().get(&vid, &id).unwrap();
        assert_eq!(raw.field("expiry").map(|f| (f.field_type, f.value.as_str())), Some((ItemFieldType::Unsupported, "")));
        w.sync();
        let card = w.local("Travel Visa").unwrap();
        let expiry = card.field("expiry").unwrap();
        assert_eq!((expiry.field_type, expiry.value.as_str()), (ItemFieldType::MonthYear, "08/2031"));

        // Synced before this: its expiry empty here, nothing changed there.
        let e = w.vault.data.entries.iter_mut().find(|e| e.item.title == "Travel Visa").unwrap();
        let f = e.item.fields.iter_mut().find(|f| f.id == "expiry").unwrap();
        (f.field_type, f.value) = (ItemFieldType::Unsupported, String::new());
        w.sync();
        let expiry = w.local("Travel Visa").unwrap().field("expiry").unwrap().clone();
        assert_eq!((expiry.field_type, expiry.value.as_str()), (ItemFieldType::MonthYear, "08/2031"), "read again");
        assert_eq!(w.vault.pending(), 0, "nothing to send");
    }

    #[test]
    fn an_unreachable_1password_changes_nothing() {
        let w = world("down");
        let snap = w.vault.snapshot(ACCOUNT, true);
        assert!(super::plan(&[snap], "olo-passwords-sync-nobody-here").is_err());
        assert!(w.vault.data.entries.is_empty());
    }

    /// A plan shows every change, both ways, and changes nothing itself.
    #[test]
    fn nothing_changes_until_approved() {
        use super::What;
        let mut w = world("review");
        let first = w.plan();
        assert_eq!(first.rows.len(), w.remote().len(), "every item to bring in is listed");
        assert!(first.rows.iter().all(|r| r.here && r.what == What::Add));
        drop(first);
        assert!(w.vault.data.entries.is_empty(), "declined: nothing here");
        w.sync();

        // An edit here, an edit there, a deletion here.
        let mut github = w.local("GitHub").unwrap();
        github.field_mut("password").unwrap().value = "new-secret".into();
        w.vault.put(&github).unwrap();
        let personal = github.vault_id.clone();
        let mail = w.local("Example Mail").unwrap();
        let mut there = w.client.items().get(&mail.vault_id, &mail.id).unwrap();
        there.title = "Mail (renamed)".into();
        w.client.items().put(&there).unwrap();
        let streaming = w.local("Streaming").unwrap();
        w.vault.delete(&streaming.vault_id, &streaming.id).unwrap();
        let (remote_before, local_before) = (w.remote(), w.local_titles());

        let plan = w.plan();
        let rows: Vec<(bool, What, &str, &str)> = plan.rows.iter().map(|r| (r.here, r.what, r.title.as_str(), r.detail.as_str())).collect();
        assert!(rows.contains(&(true, What::Change, "Mail (renamed)", "Title (was “Example Mail”)")), "{rows:?}");
        assert!(rows.contains(&(false, What::Change, "GitHub", "Password")), "{rows:?}");
        assert!(rows.contains(&(false, What::Delete, "Streaming", "")), "{rows:?}");
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(!format!("{rows:?}").contains("new-secret"), "values never shown");
        assert_eq!((w.remote(), w.local_titles()), (remote_before, local_before), "planning changes nothing");

        // Changed in 1Password between the review and the approval: not
        // overwritten.
        let mut again = w.client.items().get(&personal, &github.id).unwrap();
        again.title = "GitHub (theirs)".into();
        w.client.items().put(&again).unwrap();
        let r = super::apply(plan, &w.socket).unwrap();
        assert!(r.problems.iter().any(|e| e.item.as_deref() == Some("GitHub") && e.reason.contains("after you reviewed it")), "{:?}", r.problems);
        w.vault.apply(r.changes).unwrap();
        assert_eq!(w.client.items().get(&personal, &github.id).unwrap().title, "GitHub (theirs)");
        assert!(w.local("Mail (renamed)").is_some());
        assert!(!w.remote().iter().any(|(t, _)| t == "Streaming"));
    }

    /// 1Password won't let apps read archived items, and one in a batch
    /// fails the batch: every active item still comes in, archived ones
    /// are left out with a note, an item archived there is archived here
    /// from its listing, and a vault that can't be listed is one problem.
    #[test]
    fn archived_and_unreadable() {
        use super::What;
        let mut data = sample(ACCOUNT);
        let mut staging = data.vaults[1].clone();
        staging.vault.id = "stagingvault0000000000000a".into();
        staging.vault.title = "Staging".into();
        staging.no_access = true;
        data.vaults.push(staging);
        let mut w = world_with("archived", data);
        let personal = w.client.vaults().list(None).unwrap().into_iter().find(|v| v.title == "Personal").unwrap().id;
        // More than a batch, with one archived in the middle of it.
        let mut made = Vec::new();
        for n in 0..70 {
            let p = onepassword::ItemCreateParams::new(ItemCategory::SecureNote, personal.clone(), format!("Note {n:02}"));
            made.push(w.client.items().create(&p).unwrap());
        }
        w.client.items().archive(&personal, &made[30].id).unwrap();

        let snap = w.vault.snapshot(ACCOUNT, true);
        let plan = super::plan(&[snap], &w.socket).unwrap();
        let problems: Vec<(&str, Option<&str>, bool)> = plan.problems.iter().map(|p| (p.vault.as_str(), p.item.as_deref(), p.note)).collect();
        assert_eq!(problems.len(), 2, "{:?}", plan.problems);
        assert!(problems.contains(&("Personal", None, true)), "{problems:?}");
        assert!(problems.contains(&("Staging", None, false)), "{problems:?}");
        assert!(plan.problems.iter().any(|p| p.reason.contains("permission")));
        let r = super::apply(plan, &w.socket).unwrap();
        w.vault.apply(r.changes).unwrap();
        let active: Vec<_> = w.remote().into_iter().filter(|(_, s)| *s == ItemState::Active).collect();
        assert_eq!(w.local_titles(), active, "every active item, none archived");

        // Archived there after syncing: archived here too, from the list.
        w.client.items().archive(&personal, &made[5].id).unwrap();
        let snap = w.vault.snapshot(ACCOUNT, true);
        let plan = super::plan(&[snap], &w.socket).unwrap();
        let rows: Vec<(bool, What, &str)> = plan.rows.iter().map(|r| (r.here, r.what, r.title.as_str())).collect();
        assert_eq!(rows, vec![(true, What::Archive, "Note 05")]);
        let r = super::apply(plan, &w.socket).unwrap();
        w.vault.apply(r.changes).unwrap();
        assert!(w.local_titles().contains(&("Note 05".into(), ItemState::Archived)));
        // The note says how many were left out, and stays a note.
        let text = super::as_text(&super::grouped(r.problems));
        assert!(text.contains("Staging\n  "), "{text}");
    }

    /// Two accounts on one 1Password app: one review names each vault
    /// with its account, items go back to their own account, and an
    /// account that can't be reached is a problem, not a failure.
    #[test]
    fn several_accounts_in_one_review() {
        let mut data = sample(ACCOUNT);
        let mut work = sample("Work");
        work.uuid = "OLOTESTACCOUNT000000002".into();
        for v in &mut work.vaults {
            v.vault.id = format!("w{}", &v.vault.id[1..]);
            for i in &mut v.items {
                i.vault_id = v.vault.id.clone();
            }
        }
        data.others.push(work);
        let mut w = world_with("several", data);
        let snaps = |w: &World, accounts: &[(&str, &str)]| -> Vec<crate::vault::Snapshot> {
            accounts
                .iter()
                .enumerate()
                .map(|(i, (id, label))| {
                    let mut s = w.vault.snapshot(id, i == 0);
                    s.label = label.to_string();
                    s
                })
                .collect()
        };
        let both = [(ACCOUNT, "Home"), ("Work", "Work")];
        let plan = super::plan(&snaps(&w, &both), &w.socket).unwrap();
        assert!(plan.problems.is_empty(), "{:?}", plan.problems);
        assert!(plan.rows.iter().any(|r| r.vault == "Personal (Home)"));
        assert!(plan.rows.iter().any(|r| r.vault == "Personal (Work)"));
        let r = super::apply(plan, &w.socket).unwrap();
        w.vault.apply(r.changes).unwrap();
        let home = w.remote().len();
        assert_eq!(w.vault.data.entries.len(), home * 2, "both accounts' items");
        assert!(super::plan(&snaps(&w, &both), &w.socket).unwrap().rows.is_empty(), "nothing more");

        // An edit to a Work item goes to Work, not to the first account.
        let mut item = w.vault.data.entries.iter().find(|e| e.item.vault_id.starts_with('w') && e.item.title == "GitHub").unwrap().item.clone();
        item.title = "GitHub at work".into();
        w.vault.put(&item).unwrap();
        let r = super::apply(super::plan(&snaps(&w, &both), &w.socket).unwrap(), &w.socket).unwrap();
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        w.vault.apply(r.changes).unwrap();
        let work = Client::builder().desktop_app_integration("Work").integration_info("test", "1").desktop_socket(&w.socket).build().unwrap();
        assert_eq!(work.items().get(&item.vault_id, &item.id).unwrap().title, "GitHub at work");
        assert!(!w.remote().iter().any(|(t, _)| t == "GitHub at work"), "not in the first account");

        // One account unreachable: the rest still syncs.
        let plan = super::plan(&snaps(&w, &[(ACCOUNT, "Home"), ("Nobody", "Club")]), &w.socket).unwrap();
        assert_eq!(plan.problems.len(), 1);
        assert_eq!(plan.problems[0].vault, "Club (account)");
    }

    #[test]
    fn closing_after_a_send_does_not_duplicate_the_edit() {
        let mut w = world("closing");
        w.sync();
        let mut item = w.local("GitHub").unwrap();
        item.title = "sam".into();
        w.vault.put(&item).unwrap();
        w.vault.save().unwrap();
        let plan = w.plan();
        // Close after approval, before the reply reaches the store.
        drop(w.vault);
        let sent = super::apply(plan, &w.socket).unwrap();
        assert_eq!(sent.sent, 1);
        drop(sent);
        w.vault = Vault::open_at(w._dir.join("passwords.vault"), Some(&w._dir.join("key"))).unwrap();
        assert!(w.plan().rows.is_empty(), "an edit already sent was offered for review again");
        assert_eq!(w.sync().1, 0);
        assert_eq!(w.vault.pending(), 0);
        assert_eq!(w.sync(), (0, 0));
        assert_eq!(w.local_titles(), w.remote());
    }

    #[test]
    fn locking_after_creates_keeps_the_remote_ids() {
        let mut w = world("close-creates");
        let file = w._dir.join("sam.vault");
        let key = olo_login_key::vault_key(b"sam", [2; 16]);
        w.vault = Vault::verified(file.clone(), &key, None).unwrap();
        w.sync();
        let made = w.vault.create_vault("Work", "").unwrap();
        for name in ["ana", "kim"] {
            let item = w.vault.create(&onepassword::ItemCreateParams::new(ItemCategory::Login, made.id.clone(), name)).unwrap();
            if name == "kim" {
                w.vault.archive(&made.id, &item.id).unwrap();
            }
        }
        let old = w.local("GitHub").unwrap();
        w.vault.delete(&old.vault_id, &old.id).unwrap();
        w.vault.save().unwrap();
        let plan = w.plan();
        let send = plan.prepare(&mut w.vault).unwrap();
        let sent = send.send(&w.socket).unwrap();
        assert_eq!(sent.sent, 4);
        // Lock after 1Password has assigned ids but before the store
        // records the reply. The next open has only the files on disk.
        drop(w.vault);
        drop(sent);
        use std::os::unix::fs::PermissionsExt;
        let receipt = file.with_extension("sync");
        let bytes = std::fs::read(&receipt).unwrap();
        assert_eq!(std::fs::metadata(&receipt).unwrap().permissions().mode() & 0o777, 0o600);
        w.vault = Vault::verified(file.clone(), &key, None).unwrap();
        assert!(!w.vault.sync_lost);
        assert!(!receipt.exists());
        // A crash can leave the receipt in place after the vault save.
        drop(w.vault);
        std::fs::write(&receipt, &bytes).unwrap();
        w.vault = Vault::verified(file.clone(), &key, None).unwrap();
        assert!(!w.vault.sync_lost);
        let review = w.plan().rows.len();
        let count = w.sync();
        let mine = w.vault.data.vaults.iter().filter(|v| v.title == "Work").count();
        let theirs = w.client.vaults().list(None).unwrap().iter().filter(|v| v.title == "Work").count();
        assert_eq!((mine, theirs, review, count), (1, 1, 0, (0, 0)), "lock repeated the sync");
        assert_eq!(w.local_titles(), w.remote());
        for (name, state) in [("ana", ItemState::Active), ("kim", ItemState::Archived)] {
            assert_eq!(w.remote().iter().filter(|(t, _)| t == name).cloned().collect::<Vec<_>>(), [(name.to_owned(), state)]);
        }
        assert!(w.local("GitHub").is_none());
        assert_eq!(w.vault.pending(), 0);
        assert_eq!(w.sync(), (0, 0));
    }

    #[test]
    fn a_lost_receipt_leaves_the_vault_open_for_review() {
        let mut w = world("lost-receipt");
        let file = w._dir.join("sam.vault");
        let key = olo_login_key::vault_key(b"sam", [3; 16]);
        w.vault = Vault::verified(file.clone(), &key, None).unwrap();
        w.sync();
        let made = w.vault.create_vault("Work", "").unwrap();
        let send = w.plan().prepare(&mut w.vault).unwrap();
        drop(w.vault);
        // The store is closed before the first request goes out.
        assert!(matches!(Vault::verified(file.clone(), &key, None), Err(crate::vault::migrate::Problem::AlreadyOpen)));
        assert_eq!(send.send(&w.socket).unwrap().sent, 1);
        let receipt = file.with_extension("sync");
        let mut bytes = std::fs::read(&receipt).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&receipt, bytes).unwrap();
        w.vault = Vault::verified(file, &key, None).unwrap();
        assert!(w.vault.sync_lost, "the missing sync result needs a notice");
        assert!(w.vault.data.vaults.iter().any(|v| v.id == made.id));
        assert!(w.local("GitHub").is_some());
        assert!(w.plan().visible());
    }
}
