//! Window names belong to the outer window. The application keeps setting
//! its title, which placement, grouping and the window tip still need.

use crate::{
    layout::{Placement, restore_key},
    shell::WindowElement,
    state::{AnvilState, Backend},
};
use serde::{Deserialize, Serialize};
use smithay::utils::IsAlive;
use std::collections::HashSet;

mod mark;
pub(crate) use mark::{Mark, Request, Worker};

type Identity = (String, String);

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct WindowName {
    pub name: Option<String>,
    pub emoji: Option<String>,
    // The placement carries the app and key across a reload.
    #[serde(skip)]
    identity: Option<Identity>,
    #[serde(skip)]
    inherited: bool,
}

impl std::fmt::Debug for WindowName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowName").finish_non_exhaustive()
    }
}

fn identity(window: &WindowElement) -> Option<Identity> {
    let key = restore_key(window).filter(|k| !k.is_empty())?;
    let app = window.app_id();
    (!app.is_empty()).then(|| (olo_xdg::legacy::new_app_id(&app), key))
}

impl WindowElement {
    pub(crate) fn window_label(&self) -> String {
        self.meta().window_name.borrow().as_ref().and_then(|label| label.name.clone()).unwrap_or_else(|| self.title())
    }

    pub(crate) fn spoken_name(&self) -> String {
        let title = self.window_label();
        let label = self.meta().window_name.borrow();
        match label.as_ref().and_then(|l| l.emoji.as_deref()).and_then(emojis::get) {
            Some(emoji) if title.is_empty() => emoji.name().to_owned(),
            Some(emoji) => format!("{}, {title}", emoji.name()),
            None => title,
        }
    }

    pub(crate) fn rename(&self, name: String, emoji: Option<String>) -> Result<(), &'static str> {
        if !self.meta().placed.get() {
            return Err("the window has not opened yet");
        }
        if name.chars().nth(200).is_some() {
            return Err("a window name can have at most 200 characters");
        }
        if name.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')) {
            return Err("use a single line for the window name");
        }
        // Check the sequence against the same catalogue as the picker. Keep
        // the exact bytes even if this machine has no font that draws it.
        let emoji = emoji.filter(|e| !e.is_empty());
        if emoji.as_deref().is_some_and(|e| emojis::get(e).is_none()) {
            return Err("choose one emoji for the window");
        }
        let name = name.trim();
        let name = (!name.is_empty()).then(|| name.to_owned());
        *self.meta().window_name.borrow_mut() = (name.is_some() || emoji.is_some()).then(|| {
            Box::new(WindowName { name, emoji, identity: identity(self), inherited: false })
        });
        if self.meta().window_name.borrow().is_none() {
            self.decoration().clear_mark();
        }
        Ok(())
    }

    pub(crate) fn save_window_name(&self) -> Option<Box<WindowName>> {
        let label = self.meta().window_name.borrow();
        let label = label.as_ref()?;
        (label.identity.is_some() && label.identity == identity(self)).then(|| label.clone())
    }
}

impl<B: Backend + 'static> AnvilState<B> {
    pub(crate) fn restore_window_name(&self, window: &WindowElement, place: &mut Placement) {
        let Some(mut label) = place.window_name.take() else { return };
        let Some((app, key)) = identity(window) else { return };
        if place.transient || app != place.app_id || place.key.as_ref() != Some(&key) {
            return;
        }
        label.identity = Some((app, key));
        label.inherited = true;
        *window.meta().window_name.borrow_mut() = Some(label);
    }

    /// A second window can present the same key after the first one has
    /// returned. Drop an inherited name then. A name chosen here stays
    /// with its window, but must never travel to an ambiguous successor.
    pub(crate) fn check_window_names(&self) {
        let parked = self.parked.0.borrow();
        let windows = || self.space.elements().chain(parked.iter()).chain(self.waiting_for_display.iter()).filter(|w| w.alive());
        if !windows().any(|w| w.meta().window_name.borrow().is_some()) {
            return;
        }
        let mut seen = HashSet::new();
        let repeated: HashSet<_> = windows().filter_map(identity).filter(|key| !seen.insert(key.clone())).collect();
        for window in windows() {
            let mut slot = window.meta().window_name.borrow_mut();
            let Some(label) = slot.as_mut() else { continue };
            if let Some(key) = &label.identity
                && (repeated.contains(key) || identity(window).as_ref() != Some(key))
            {
                if label.inherited {
                    window.decoration().clear_mark();
                    *slot = None;
                    continue;
                } else {
                    label.identity = None;
                }
            }
            self.prepare_mark(window, label.emoji.as_deref());
        }
    }
}
