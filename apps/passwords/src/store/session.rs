//! Only this worker keeps a password key between opens. A pending
//! recovery belongs to the verified attempt that asked for it.
use super::*;
use crate::vault::{
    self,
    migrate::{Kept, Problem},
};
use zeroize::Zeroizing;

pub type PasswordKey = Zeroizing<[u8; 49]>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OpenSource {
    Prompt,
    Screen,
    Deskbar,
    Biometric,
    Reload,
}

pub enum Open {
    Verified(PasswordKey, OpenSource),
    Cached,
    ScreenCached,
    Reload,
    Previous(Zeroizing<String>),
    Retry,
    Confirm,
    Keep,
    Copy,
}

pub enum Need {
    Password,
    Previous,
    AlreadyOpen,
    Confirm,
    Exchange,
    Changed,
    Damaged,
    Newer,
    Keyring,
    Kept { first: bool },
}

pub struct Opened {
    pub source: OpenSource,
    pub sync_lost: bool,
    pub pending: bool,
    pub kept: Option<Kept>,
}

enum Question {
    Previous,
    Busy,
    Confirm,
    Keep(Kept),
}

struct Pending {
    key: PasswordKey,
    source: OpenSource,
    question: Question,
    generation: u64,
}

#[derive(Default)]
pub(super) struct Session {
    cached: Option<([u8; 16], PasswordKey)>,
    pending: Option<Pending>,
    pub(super) draft: Option<vault::draft::Draft>,
}

impl Session {
    pub(super) fn carry(&mut self, generation: u64, open: bool) -> crate::reload::Held {
        crate::reload::Held { generation, open: open && self.cached.is_some(), cached: self.cached.take(), draft: self.draft.take() }
    }

    pub(super) fn resume(&mut self, held: crate::reload::Held) {
        self.cached = held.cached;
        self.draft = held.draft;
    }

    pub(super) fn close(&mut self, forget: bool) {
        self.pending = None;
        if forget {
            self.cached = None;
        }
    }

    pub(super) fn open(&mut self, method: Open, generation: u64, fresh: &impl Fn() -> bool) -> Result<(Vault, Opened), (OpenSource, Need)> {
        let file = vault::path();
        let pending = self.pending.take().filter(|p| p.generation + 1 == generation);
        let mut kept = None;
        let mut confirm = false;
        let mut retry = false;
        let mut previous = None;
        let mut cached = None;
        let (key, source) = match method {
            Open::Verified(key, source) if source != OpenSource::Biometric => (key, source),
            how @ (Open::Cached | Open::ScreenCached | Open::Reload) => {
                let source = match how {
                    Open::ScreenCached => OpenSource::Screen,
                    Open::Reload => OpenSource::Reload,
                    _ => OpenSource::Biometric,
                };
                let Some((id, key)) = &self.cached else { return Err((source, Need::Password)) };
                cached = Some(*id);
                (key.clone(), source)
            }
            Open::Previous(password) => {
                let Some(Pending { key, source, question: Question::Previous, .. }) = pending else { return Err((OpenSource::Prompt, Need::Password)) };
                previous = Some(olo_login_key::vault_key(password.as_bytes(), key[1..17].try_into().unwrap()));
                (key, source)
            }
            Open::Retry => {
                let Some(Pending { key, source, question: Question::Busy, .. }) = pending else { return Err((OpenSource::Prompt, Need::Password)) };
                retry = true;
                (key, source)
            }
            Open::Confirm => {
                let Some(Pending { key, source, question: Question::Confirm, .. }) = pending else { return Err((OpenSource::Prompt, Need::Password)) };
                confirm = true;
                (key, source)
            }
            Open::Keep => {
                let Some(Pending { key, source, question: Question::Keep(save), .. }) = pending else { return Err((OpenSource::Prompt, Need::Password)) };
                kept = Some(save);
                (key, source)
            }
            _ => return Err((OpenSource::Prompt, Need::Password)),
        };
        if !fresh() {
            return Err((source, Need::Password));
        }
        let result = if let Some(id) = cached {
            Vault::cached(file.clone(), &key, id)
        } else if let Some(save) = &kept {
            Vault::keep_committed(file.clone(), &key, save)
        } else if confirm {
            Vault::confirmed_alone(file.clone(), &key)
        } else {
            Vault::verified(file.clone(), &key, previous.as_deref())
        };
        match result {
            Ok(v) => {
                let id = v.id();
                if fresh() {
                    self.cached = Some((id, key));
                }
                let opened = Opened { source, sync_lost: v.sync_lost, pending: v.cleanup_pending(), kept };
                Ok((v, opened))
            }
            Err(reason) => {
                if cached.is_some() {
                    self.cached = None;
                    return Err((source, Need::Password));
                }
                let mut ask = None;
                let conflict = if kept.is_none() && matches!(reason, Problem::Changed | Problem::Damaged | Problem::Missing) { Kept::inspect(&file) } else { None };
                let need = if let Some(save) = conflict {
                    let first = save.first();
                    ask = Some(Question::Keep(save));
                    Need::Kept { first }
                } else {
                    match reason {
                        Problem::Previous => {
                            ask = Some(Question::Previous);
                            Need::Previous
                        }
                        Problem::AlreadyOpen if confirm => Need::Exchange,
                        Problem::AlreadyOpen if retry && file.with_extension("tmp").is_file() => {
                            ask = Some(Question::Confirm);
                            Need::Confirm
                        }
                        Problem::AlreadyOpen => {
                            ask = Some(Question::Busy);
                            Need::AlreadyOpen
                        }
                        Problem::Changed => Need::Changed,
                        Problem::Keyring | Problem::Missing => Need::Keyring,
                        Problem::Newer => Need::Newer,
                        Problem::Damaged => Need::Damaged,
                        Problem::Io(e) => {
                            tracing::warn!(kind = ?e.kind(), "could not open the vault");
                            Need::Damaged
                        }
                    }
                };
                if let Some(question) = ask {
                    self.pending = Some(Pending { key, source, question, generation });
                }
                Err((source, need))
            }
        }
    }

    pub(super) fn retry(&self, vault: &mut Vault) -> bool {
        if let Some((id, key)) = &self.cached
            && vault.id() == *id
        {
            vault.retry_cleanup(key);
        }
        vault.cleanup_pending()
    }
}
