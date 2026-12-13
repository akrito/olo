//! Each computer's pool is its own (Ben, 2026-12-01: "a remote machine
//! just has its own token pool"): the desktop's, and one on each Rex host
//! that has one (`olo-pool-host`), each with its own accounts, sign-ins,
//! meters and reset credits, each renewing and claiming for itself, none
//! asking another for anything. What was here before is gone: a desktop
//! pool that carried its accounts to its hosts, handed each sign-in to
//! the host to keep, borrowed it back and had the host claim its resets.
//!
//! **One pool renews each sign-in.** A provider's refresh token is spent
//! once: renewed by two pools, the second is refused, and a provider may
//! end the whole sign-in for it. So a sign-in lives in one pool, and what
//! goes between two is only ever a sign-in **moved**, by hand: Olo Rex
//! Client's Sync from Desktop asks the desktop's pool to give the accounts
//! the person chose ([`Shared::give`]) and the host's to take them
//! ([`Shared::take`]). The giver marks each `kept_on` the pool it went to,
//! in its vault, before the sign-in leaves it; from then on it neither
//! uses, renews, reads nor claims for that account (`Pool::usable`), and
//! says where it went, until the person signs in to it there again
//! (`reauth_locked` clears the mark). It keeps the sign-in it gave, unused,
//! so that a sync that never arrived can be made again and loses nothing.
//! The taker adds the account, or puts the sign-in in place of one it has
//! that is signed out or older; one it has and can use is left as it is
//! (a sign-in it renewed since is newer than the giver's copy of it).
//!
//! An account marked `kept_on` by a build from before (handed to a host to
//! keep, borrowed back) reads the same way here: its sign-in is that
//! host's pool's now.

use std::{future::Future, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Shared, reauth_locked, same_sign_in, taken_in};
use crate::model::{Account, Credential, Provider, next_login};

/// An account as it goes from one pool to another (Sync from Desktop):
/// who it is, and its sign-in whole. Nothing of a pool's own reading of it
/// (use, meters, waits): the taker reads those for itself.
#[derive(Clone, Serialize, Deserialize)]
pub struct Synced {
    pub name: String,
    pub provider: Provider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Claude's organization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    /// The number of the sign-in (`Account::login`): what tells one made
    /// anew from the same one renewed.
    #[serde(default)]
    pub login: i64,
    /// The taker's own row it is for, where the giver knows it (Sign In
    /// Again chosen on that row, the sign-in made in the browser): taken
    /// as that row's where it is that account's. A pool from before reads
    /// none, and finds the row by its email.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_id: Option<String>,
    pub credential: Credential,
}

impl std::fmt::Debug for Synced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // (Never its sign-in.)
        f.debug_struct("Synced").field("name", &self.name).field("provider", &self.provider).field("email", &self.email).field("login", &self.login).finish_non_exhaustive()
    }
}

/// What became of one account a pool was given ([`Shared::take`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Took {
    /// It wasn't here: added, with its sign-in.
    Added,
    /// It was here, signed out or with an older sign-in: its sign-in is
    /// the one given now.
    Updated,
    /// It was here with a sign-in at least as new, which stays.
    Kept,
}

/// One account of a sync, as the pool that took it has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taken {
    /// Its id here.
    pub id: String,
    pub name: String,
    pub provider: Provider,
    pub took: Took,
}

/// Whether two rows are one account at its provider: the same provider and
/// the same email, whatever its case (the same subscription signed in on
/// two computers has two ids).
pub fn same_account(provider: Provider, email: Option<&str>, other_provider: Provider, other_email: Option<&str>) -> bool {
    provider == other_provider && matches!((email, other_email), (Some(a), Some(b)) if !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()))
}

impl Shared {
    /// This pool is a Rex host's from now on: it serves through its proxy
    /// alone, never by address (a host has other people on it).
    pub fn set_hosted(&self) {
        self.hosted.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn is_hosted(&self) -> bool {
        self.hosted.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Where this pool's own work runs, for one that doesn't serve (a
    /// test's: the gateway sets its own as it starts).
    pub fn set_runtime(&self, runtime: tokio::runtime::Handle) {
        *self.runtime.lock().unwrap() = Some(runtime);
    }

    /// Whether the pool's accounts are open (the vault read): before, what
    /// it knows of them is nothing, never that there are none.
    pub fn is_open(&self) -> bool {
        self.pool.lock().unwrap().loaded
    }

    /// `work` done on the gateway's own threads and waited for, from a
    /// thread that isn't one of them (the control socket's). None before
    /// the gateway runs, or where it took longer than an asking may.
    pub fn wait<T: Send + 'static>(&self, work: impl Future<Output = T> + Send + 'static) -> Option<T> {
        let runtime = self.runtime.lock().unwrap().clone()?;
        let (tx, rx) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            let _ = tx.send(work.await);
        });
        rx.recv_timeout(Duration::from_secs(90)).ok()
    }

    pub fn has_runtime(&self) -> bool {
        self.runtime.lock().unwrap().is_some()
    }

    /// Whether the pool is turned off whole (`clients::set_off`): every
    /// client's requests pass straight through.
    pub fn is_off(&self) -> bool {
        self.off.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The pool turned off whole, or on again, from the next request:
    /// what `route` goes by. (Kept across restarts by whoever sets it:
    /// `clients::set_off`.)
    pub fn set_off(&self, off: bool) {
        self.off.store(off, std::sync::atomic::Ordering::SeqCst);
        tracing::info!("pool: turned {}", if off { "off: every client passes through on its own sign-in" } else { "on" });
        self.nudge();
    }

    /// How this pool's service is started again when it's asked to be
    /// (`host::Ask::Restart`): the desktop app's hand-over to a copy of
    /// itself. A host's needs none (`host::hand_over`).
    pub fn on_restart(&self, restart: impl Fn() + Send + Sync + 'static) {
        *self.restarter.lock().unwrap() = Some(Arc::new(restart));
    }

    /// Asks for the service to start again ([`Shared::on_restart`]); false
    /// where nothing here can.
    pub fn restart(&self) -> bool {
        let restart = self.restarter.lock().unwrap().clone();
        restart.map(|restart| restart()).is_some()
    }

    /// The accounts `ids` given to the pool named `to` (Sync from Desktop,
    /// the giver's side): each marked `kept_on` it and written into the
    /// vault before its sign-in is handed out, so that from the moment
    /// another pool may renew it this one never does, whatever becomes of
    /// what is answered. All of them, or none: one that can't be given
    /// (not here, signed out, with no refresh token, its sign-in not saved
    /// yet, a reset claim of its own unsettled) is said, and nothing is
    /// marked. One given to `to` before is given again as it is (a sync
    /// that never arrived, made again).
    pub async fn give(&self, ids: &[String], to: &str) -> Result<Vec<Synced>, String> {
        let to = to.trim();
        if to.is_empty() {
            return Err("No pool was named to give them to.".into());
        }
        let wanted: Vec<(String, Provider)> = {
            let p = self.pool.lock().unwrap();
            if !p.loaded {
                return Err(p.error.clone().unwrap_or_else(|| "The pool’s accounts aren’t open yet.".into()));
            }
            let mut wanted = Vec::new();
            for id in ids {
                let a = p.account(id).filter(|a| a.provider.is_served()).ok_or_else(|| "One of those accounts isn’t in the pool any more.".to_owned())?;
                if !wanted.iter().any(|(w, _)| w == id) {
                    wanted.push((a.id.clone(), a.provider));
                }
            }
            wanted
        };
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        // (No reset claim and no renewal of any of them under way while
        // they're marked: each provider's claims, then each account's own
        // lock, in one order every time.)
        let mut providers: Vec<Provider> = wanted.iter().map(|(_, p)| *p).collect();
        providers.sort();
        providers.dedup();
        let mut gates = Vec::new();
        let _work = providers.iter().copied().map(crate::ownership::admit).collect::<Result<Vec<_>, _>>()?;
        for p in providers {
            gates.push(self.claims_gate(p).lock_owned().await);
        }
        let mut order: Vec<&String> = wanted.iter().map(|(id, _)| id).collect();
        order.sort();
        let mut held = Vec::new();
        for id in order {
            held.push(self.lock_for(id).lock_owned().await);
        }
        let (given, before) = {
            let mut p = self.pool.lock().unwrap();
            let mut given = Vec::new();
            for (id, _) in &wanted {
                let a = p.account(id).ok_or_else(|| "One of those accounts left the pool meanwhile.".to_owned())?;
                let name = a.name.clone();
                if a.kept_on.as_deref().is_some_and(|k| k != to) {
                    return Err(format!("{name}’s sign-in is kept on {}.", a.kept_on.as_deref().unwrap_or_default()));
                }
                if a.signed_out.is_some() {
                    return Err(format!("{name} is signed out here: sign in to it first."));
                }
                if a.redeeming.is_some() {
                    return Err(format!("A reset credit is being claimed for {name}. Try again in a minute."));
                }
                if p.unsaved.contains_key(id) {
                    return Err(format!("{name}’s sign-in isn’t saved here yet. Try again in a moment."));
                }
                let c = p.saved.credentials.get(id).filter(|c| c.refresh.is_some()).ok_or_else(|| format!("{name} has no sign-in here that another pool could keep."))?;
                given.push(Synced { name, provider: a.provider, email: a.email.clone(), plan: a.plan.clone(), org: a.org.clone(), login: a.login, for_id: None, credential: c.clone() });
            }
            let mut before = Vec::new();
            for (id, _) in &wanted {
                if let Some(a) = p.account_mut(id) {
                    before.push((id.clone(), a.kept_on.replace(to.to_owned())));
                }
            }
            (given, before)
        };
        self.touch();
        if let Err(e) = super::blocking(|| self.keep(Duration::from_secs(10))) {
            {
                let mut p = self.pool.lock().unwrap();
                for (id, was) in before {
                    if let Some(a) = p.account_mut(&id) {
                        a.kept_on = was;
                    }
                }
            }
            self.touch();
            return Err(format!("That they were given couldn’t be saved here ({e}), so nothing was given."));
        }
        drop(held);
        drop(gates);
        tracing::info!("pool: {} account(s) given to {to}’s pool, which keeps their sign-ins from now on", given.len());
        Ok(given)
    }

    /// Accounts given to this pool taken in (Sync from Desktop, the
    /// taker's side), and what became of each: one it hasn't is added;
    /// one it has (the same provider and email, or the very sign-in) gets
    /// the sign-in given where its own is signed out, missing, or of a
    /// sign-in made before the one given (`Account::login`); one it has and
    /// can use stays as it is. In the vault before it's answered: where
    /// that can't be written, nothing is said taken, and what was added is
    /// taken out again.
    pub fn take(self: &Arc<Self>, accounts: Vec<Synced>, from: &str) -> Result<Vec<Taken>, String> {
        let _work = accounts.iter().map(|a| crate::ownership::admit(a.provider)).collect::<Result<Vec<_>, _>>()?;
        let mut taken = Vec::new();
        let mut added: Vec<String> = Vec::new();
        let mut signed_in: Vec<(String, super::Reauthed)> = Vec::new();
        {
            let mut p = self.pool.lock().unwrap();
            if !p.loaded {
                return Err(p.error.clone().unwrap_or_else(|| "The pool’s accounts aren’t open yet.".into()));
            }
            // (All of them looked at before any is taken: one that can't be
            // refuses the lot with nothing changed, as it says.)
            for s in &accounts {
                if !s.provider.is_served() {
                    return Err(format!("This Token Pool doesn’t serve {}.", s.provider.client()));
                }
                if s.credential.access.trim().is_empty() {
                    return Err(format!("{} came with no sign-in.", s.name));
                }
            }
            for s in accounts {
                // (The row it was made for, where it is that row's account:
                // of two rows with one email, the one asked for. Never a
                // row of another account's: that one is found by its own
                // email, or is new.)
                let named = s
                    .for_id
                    .as_deref()
                    .and_then(|id| p.account(id))
                    .filter(|a| a.provider == s.provider && (a.email.is_none() || s.email.is_none() || same_account(a.provider, a.email.as_deref(), s.provider, s.email.as_deref())));
                let existing = named
                    .or_else(|| p.saved.accounts.iter().find(|a| same_account(a.provider, a.email.as_deref(), s.provider, s.email.as_deref())))
                    .or_else(|| p.saved.accounts.iter().find(|a| a.provider == s.provider && p.saved.credentials.get(&a.id).is_some_and(|c| same_sign_in(c, &s.credential))))
                    .map(|a| a.id.clone());
                let Some(id) = existing else {
                    let id = crate::store::new_id();
                    let mut a = Account::new(id.clone(), s.name.clone(), s.provider);
                    (a.email, a.plan, a.org) = (s.email.clone(), s.plan.clone(), s.org.clone());
                    a.login = if s.login > 0 { s.login } else { next_login(0) };
                    taken_in(&mut p, &id);
                    p.saved.credentials.insert(id.clone(), s.credential);
                    p.saved.accounts.push(a);
                    added.push(id.clone());
                    taken.push(Taken { id, name: s.name, provider: s.provider, took: Took::Added });
                    continue;
                };
                let (name, usable, login) = {
                    let a = p.account(&id).expect("found above");
                    let has = p.saved.credentials.get(&id).is_some_and(|c| c.refresh.is_some());
                    (a.name.clone(), has && a.signed_out.is_none() && a.kept_on.is_none(), a.login)
                };
                if usable && s.login <= login {
                    taken.push(Taken { id, name, provider: s.provider, took: Took::Kept });
                    continue;
                }
                taken_in(&mut p, &id);
                let (email, plan, org, their_login) = (s.email.clone(), s.plan.clone(), s.org.clone(), s.login);
                let Some(r) = reauth_locked(&mut p, &id, s.credential, |a| {
                    if email.is_some() {
                        a.email = email;
                    }
                    if plan.is_some() {
                        a.plan = plan;
                    }
                }) else {
                    continue;
                };
                if let Some(a) = p.account_mut(&id) {
                    // (The sign-in's own number, where the giver knows it:
                    // the same one given again later is known for it.)
                    a.login = a.login.max(their_login);
                    if a.org.is_none() {
                        a.org = org;
                    }
                }
                signed_in.push((id.clone(), r));
                taken.push(Taken { id, name, provider: s.provider, took: Took::Updated });
            }
        }
        self.touch();
        if let Err(e) = self.keep(Duration::from_secs(10)) {
            // (Not in the vault: none of it is said taken. What was added
            // goes again; one updated keeps the sign-in given, which is
            // the giver's to give again and no worse than what it had.)
            {
                let mut p = self.pool.lock().unwrap();
                for id in &added {
                    p.saved.accounts.retain(|a| &a.id != id);
                    p.saved.credentials.remove(id);
                    p.unsaved.remove(id);
                }
            }
            self.touch();
            return Err(format!("They couldn’t be saved here ({e}), so nothing was taken."));
        }
        for id in added {
            self.sync_soon(Some(id));
        }
        for (id, r) in signed_in {
            self.after_reauth(&id, r);
        }
        self.capture(false);
        tracing::info!(
            "pool: {} account(s) given by {from}: {} added, {} updated, {} kept as they were",
            taken.len(),
            taken.iter().filter(|t| t.took == Took::Added).count(),
            taken.iter().filter(|t| t.took == Took::Updated).count(),
            taken.iter().filter(|t| t.took == Took::Kept).count()
        );
        Ok(taken)
    }

    /// How this pool stands, for agents and the command line: the status
    /// agents read (no sign-ins), and for each account whether its sign-in
    /// is kept here and until when it lasts.
    pub fn hosted_status(&self) -> Value {
        let p = self.pool.lock().unwrap();
        let mut status = super::status_json(&p);
        let kept: Vec<Value> = p
            .saved
            .accounts
            .iter()
            .filter(|a| a.provider.is_served())
            .map(|a| {
                let c = p.saved.credentials.get(&a.id);
                json!({"id": a.id, "kept": c.is_some_and(|c| c.refresh.is_some()) && a.kept_on.is_none(), "kept_on": a.kept_on, "expires_at": c.and_then(|c| c.expires_at), "login": a.login})
            })
            .collect();
        status["sign_ins"] = Value::Array(kept);
        status["hosted"] = json!(self.is_hosted());
        status["version"] = json!(crate::host::VERSION);
        if let Some(rel) = crate::host::release_display() {
            status["release"] = json!(rel);
        }
        if let Some(ver) = crate::host::RELEASE_VERSION.filter(|s| !s.is_empty()) {
            status["release_version"] = json!(ver);
        }
        status["providers"] = json!(Provider::SERVED);
        status["never_credits"] = json!(p.saved.never_credits);
        status["off"] = json!(self.is_off());
        status
    }

    /// The accounts whose sign-in went to another pool, with where
    /// (`Account::kept_on`), as they were found when the vault opened: a
    /// build from before borrowed each back from its keeper and had it
    /// claim for it, and what it kept of that (claims asked of a keeper,
    /// still unsettled; a host waiting on a desktop to claim) means nothing
    /// now and is dropped. The sign-ins stay where they are.
    pub(super) fn settle_sharing(saved: &mut crate::store::Saved) -> usize {
        saved.pending_remote_claims.clear();
        saved.remote_claims.clear();
        saved.legacy_desktop_claims = false;
        let mut kept_elsewhere = 0;
        for a in &mut saved.accounts {
            a.reauth_pending_host = None;
            // (Held here a day for a host its account moved to: no host is
            // handed anything any more.)
            a.kept_for = None;
            if a.kept_on.is_some() {
                kept_elsewhere += 1;
                // (A claim asked of its keeper, never answered: the
                // keeper's own to make now.)
                a.redeeming = None;
            }
        }
        kept_elsewhere
    }
}
