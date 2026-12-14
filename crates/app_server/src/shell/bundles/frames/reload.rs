//! A bundle returns through the same saved places as its windows. A
//! place matched by title or process alone can restore geometry, never
//! membership. Only a unique app and restore key can do that.

use super::*;
use crate::layout::Placement;
use serde::{Deserialize, Serialize};

/// The login's counters survive even if every window has closed.
#[derive(Serialize, Deserialize)]
pub(crate) struct Login {
    session: String,
    next_id: u64,
    numbers: Vec<(Kind, u64)>,
    masked: BTreeSet<String>,
}

/// Travels with one placement, including if the app exits before
/// app_server does. Keep the user's label, never the window title.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SavedTab {
    bundle: u64,
    numbers: Vec<(Kind, u64)>,
    name: String,
    app_only: bool,
    hidden: bool,
    number: u64,
    last_number: u64,
    inside: bool,
    former_front: bool,
    target: Selection,
}

#[derive(Clone, Serialize, Deserialize)]
enum Selection {
    Bundle,
    Here,
    Other,
}

impl std::fmt::Debug for SavedTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedTab").field("bundle", &self.bundle).finish_non_exhaustive()
    }
}

type Identity = (String, String);

fn identity(app: &str, key: Option<&str>) -> Option<Identity> {
    let key = key.filter(|s| !s.is_empty() && !app.is_empty())?;
    Some((app.to_owned(), key.to_owned()))
}

fn duplicates(keys: impl Iterator<Item = Identity>) -> BTreeSet<Identity> {
    let mut seen = BTreeSet::new();
    keys.filter(|key| !seen.insert(key.clone())).collect()
}

/// Include unbundled windows in the check. A duplicate on the strip
/// makes the identity just as ambiguous as a duplicate in the bundle.
pub(crate) fn check_places(places: &mut [Placement]) {
    if !places.iter().any(|p| p.bundle.is_some() || p.window_name.is_some()) {
        return;
    }
    let repeated = duplicates(places.iter().filter_map(|p| identity(&p.app_id, p.key.as_deref())));
    for p in places {
        if identity(&p.app_id, p.key.as_deref()).is_none_or(|key| repeated.contains(&key)) {
            p.bundle = None;
            p.window_name = None;
        }
    }
}

#[derive(Default)]
pub(super) struct Returns {
    pub(super) waiting: BTreeMap<u64, SavedTab>,
    pub(super) claimed: BTreeMap<u64, Identity>,
}

impl Bundles {
    pub(super) fn knows(&self, id: u64) -> bool {
        self.of(id).is_some() || self.returns.waiting.contains_key(&id)
    }

    pub(super) fn hidden_group(&self, id: u64) -> Option<u64> {
        self.record(id).and_then(|r| r.place.hidden).or_else(|| self.returns.waiting.get(&id).filter(|saved| saved.hidden).map(|saved| saved.bundle))
    }

    pub(crate) fn login(&self, session: String) -> Option<Login> {
        if session.is_empty() || (self.session.next_id == 0 && self.session.masked.is_empty()) {
            return None;
        }
        Some(Login { session, next_id: self.session.next_id, numbers: self.session.numbers.iter().map(|(kind, n)| (kind.clone(), *n)).collect(), masked: self.session.masked.clone() })
    }

    pub(crate) fn resume(&mut self, session: &str, login: Login) {
        if !session.is_empty() && session == login.session {
            self.session = Session { next_id: login.next_id, numbers: login.numbers.into_iter().collect(), masked: login.masked };
        }
    }

    pub(crate) fn save_tab(&self, id: u64) -> Option<SavedTab> {
        if let Some(waiting) = self.returns.waiting.get(&id) {
            return Some(waiting.clone());
        }
        let record = self.record(id)?;
        let b = &record.bundle;
        Some(SavedTab {
            bundle: b.id,
            numbers: b.numbers.iter().map(|(kind, n)| (kind.clone(), *n)).collect(),
            name: b.custom.clone(),
            app_only: b.app_only,
            hidden: record.place.hidden.is_some(),
            number: b.places[&id],
            last_number: b.last_number,
            inside: b.contains(id),
            former_front: b.former_front == id,
            target: match b.target {
                Target::Window(w) if w == id => Selection::Here,
                Target::Bundle => Selection::Bundle,
                _ => Selection::Other,
            },
        })
    }

    pub(crate) fn claim(&mut self, id: u64, app: &str, key: Option<&str>, p: &Placement) {
        let Some(saved) = p.bundle.as_deref() else { return };
        if saved.bundle == 0 || saved.bundle > self.session.next_id || p.transient || p.app_id != app || p.key.as_deref() != key {
            return;
        }
        let Some(who) = identity(app, key) else { return };
        self.returns.claimed.insert(id, who);
        self.returns.waiting.insert(id, saved.clone());
        self.dirty = true;
    }

    /// A second claimant might show up after the first already has
    /// its tab. A lost or changed key can't keep a window tucked away.
    fn check_claims(&mut self, live: BTreeMap<u64, Option<Identity>>) {
        let repeated = duplicates(live.values().flatten().cloned());
        let mut expose = Vec::new();
        self.returns.claimed.retain(|id, key| {
            if !live.contains_key(id) {
                self.returns.waiting.remove(id);
                return false;
            }
            if live[id].as_ref() != Some(key) || repeated.contains(key) {
                expose.push(*id);
                return false;
            }
            true
        });
        for id in expose {
            self.reveal(id);
        }
    }

    pub(super) fn check_returned(&mut self, windows: &[WindowElement]) {
        if !self.returns.claimed.is_empty() {
            self.check_claims(windows.iter().map(|w| (w.id(), identity(&w.app_id(), crate::layout::restore_key(w).as_deref()))).collect());
        }
    }

    /// Group returns are independent of map order. A single window
    /// waiting for its peers stays on the strip. Only a second proven
    /// member in the same live stack can bring the bundle back.
    pub(super) fn restore_groups(&mut self, stacks: &[Stack]) {
        if self.returns.waiting.is_empty() {
            return;
        }
        for Stack { place, frame } in stacks {
            let mut here = BTreeMap::<u64, Vec<u64>>::new();
            for tab in &frame.tabs {
                if let Some(saved) = self.returns.waiting.get(&tab.id) {
                    here.entry(saved.bundle).or_default().push(tab.id);
                }
            }
            for (id, ids) in here {
                let existing = self.records.iter_mut().find(|r| r.bundle.id == id);
                let bundle = if let Some(record) = existing {
                    if !frame.tabs.iter().any(|t| record.bundle.places.contains_key(&t.id)) {
                        // Another stack already owns this bundle.
                        for w in ids {
                            self.returns.waiting.remove(&w);
                        }
                        continue;
                    }
                    &mut record.bundle
                } else {
                    if ids.len() < 2 {
                        continue;
                    }
                    let saved = &self.returns.waiting[&ids[0]];
                    let bundle = Bundle {
                        id,
                        automatic: frame.app_kind(),
                        numbers: saved.numbers.iter().cloned().collect(),
                        custom: saved.name.clone(),
                        app_only: saved.app_only,
                        last_number: saved.last_number,
                        places: BTreeMap::new(),
                        inside: BTreeSet::new(),
                        revealed: BTreeSet::new(),
                        former_front: frame.front,
                        target: Target::Window(frame.front),
                        undo: None,
                    };
                    self.records.push(Record { place: place.clone(), bundle, view: Default::default() });
                    &mut self.records.last_mut().unwrap().bundle
                };
                for w in ids {
                    let saved = self.returns.waiting.remove(&w).unwrap();
                    bundle.places.insert(w, saved.number);
                    bundle.last_number = bundle.last_number.max(saved.last_number);
                    bundle.app_only |= saved.app_only;
                    if saved.inside {
                        bundle.inside.insert(w);
                    }
                    if saved.former_front {
                        bundle.former_front = w;
                    }
                    match saved.target {
                        Selection::Here => bundle.target = Target::Window(w),
                        Selection::Bundle => bundle.target = Target::Bundle,
                        Selection::Other => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(ids: &[u64]) -> Stack {
        let app = "olo.terminal";
        let tabs = ids.iter().map(|&id| Tab::new(id, app.into(), true, false)).collect();
        let place = Place { key: GroupKey::App(app.into()), display: "A".into(), workspace: 0, hidden: None };
        Stack { place, frame: Frame { tabs, front: *ids.last().unwrap(), hold: None } }
    }

    fn saved() -> (Bundles, Vec<Placement>) {
        let mut bundles = Bundles::default();
        bundles.add(stack(&[1, 2, 3, 4]), &[1, 2, 3, 4]).unwrap();
        bundles.reveal(3);
        let group = &mut bundles.record_mut(1).unwrap().bundle;
        group.rename("Amber");
        group.use_app_names_only(true);
        let mut places = Vec::new();
        for id in 1..=4 {
            let mut p: Placement = serde_json::from_value(serde_json::json!({
                "app_id":"olo.terminal", "title":"same", "pid":99, "x":30, "y":40,
                "workspace":0, "at":1, "minimized":false, "focused":false,
                "key":format!("window-{id}"), "tab_order":id
            }))
            .unwrap();
            p.bundle = bundles.save_tab(id).map(Box::new);
            places.push(p);
        }
        (bundles, places)
    }

    fn reload(bundles: &Bundles, places: Vec<Placement>) -> (Bundles, Vec<Placement>) {
        let data = serde_json::to_vec(&places).unwrap();
        let mut back: Vec<Placement> = serde_json::from_slice(&data).unwrap();
        check_places(&mut back);
        let login = serde_json::to_vec(&bundles.login("sam".into()).unwrap()).unwrap();
        let mut next = Bundles::default();
        next.resume("sam", serde_json::from_slice(&login).unwrap());
        (next, back)
    }

    #[test]
    fn a_second_reload_keeps_partial_returns_without_hiding_an_unknown_window() {
        let (before, places) = saved();
        let (mut first, mut places) = reload(&before, places);
        first.claim(12, "olo.terminal", Some("window-2"), &places[1]);
        first.reconcile(vec![stack(&[12, 13])]);
        assert!(first.of(12).is_none());
        places[1].bundle = first.save_tab(12).map(Box::new);
        let (mut next, placed) = reload(&first, places);
        // Same title and process, wrong key. It can take a place but
        // cannot bring back the tab that used to occupy it.
        next.claim(21, "olo.terminal", Some("window-9"), &placed[0]);
        next.claim(22, "olo.terminal", Some("window-2"), &placed[1]);
        next.claim(23, "olo.terminal", Some("window-3"), &placed[2]);
        next.reconcile(vec![stack(&[21, 22, 23])]);
        next.claim(24, "olo.terminal", Some("window-4"), &placed[3]);
        let live = || stack(&[21, 22, 23, 24]);
        next.reconcile(vec![live()]);
        let b = next.of(22).unwrap();
        assert_eq!(b.name(str::to_owned, &[]), "Amber");
        assert_eq!(b.members(&live().frame).collect::<Vec<_>>(), [22, 24]);
        assert_eq!(b.target(), Target::Window(23));
        let rows = b.rows(&live().frame, &next.session, str::to_owned, |_| panic!("asked for a masked title"));
        assert_eq!(rows[0].name, tr!("Window {}", 2));
        assert_eq!(rows[1].name, tr!("Window {}", 4));
    }

    #[test]
    fn neither_a_duplicate_saved_key_nor_a_duplicate_return_can_hide_a_window() {
        let (before, mut places) = saved();
        places[2].key = places[0].key.clone();
        let (mut next, placed) = reload(&before, places);
        for (i, p) in placed.iter().enumerate() {
            next.claim(11 + i as u64, &p.app_id, p.key.as_deref(), p);
        }
        let live = || stack(&[11, 12, 13, 14, 15]);
        next.reconcile(vec![live()]);
        assert_eq!(next.of(12).unwrap().members(&live().frame).collect::<Vec<_>>(), [12, 14]);
        // A duplicate shows up after its twin has already claimed the place.
        let live_keys = [1, 2, 1, 4, 4].into_iter().enumerate().map(|(i, n)| (11 + i as u64, identity("olo.terminal", Some(&format!("window-{n}"))))).collect();
        next.check_claims(live_keys);
        assert_eq!(next.of(12).unwrap().members(&live().frame).collect::<Vec<_>>(), [12]);
    }

    #[test]
    fn closing_every_group_keeps_the_next_number_until_logout() {
        let (mut before, _) = saved();
        before.reconcile(Vec::new());
        let mut next = Bundles::default();
        next.resume("sam", before.login("sam".into()).unwrap());
        next.add(stack(&[7, 8]), &[7, 8]).unwrap();
        assert_eq!(next.of(7).unwrap().name(|_| "Terminal".into(), &[]), "Terminal 2");
        let mut later = Bundles::default();
        later.resume("dana", next.login("sam".into()).unwrap());
        later.add(stack(&[7, 8]), &[7, 8]).unwrap();
        assert_eq!(later.of(7).unwrap().name(|_| "Terminal".into(), &[]), "Terminal 1");
    }
}
