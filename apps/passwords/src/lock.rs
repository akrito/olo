//! Locking: Passwords opens locked and locks again when idle. Touch ID
//! (fprintd) unlocks it, a touch of a security key set up (`olo_fido`:
//! the password it keeps, checked as one typed), a look (face unlock,
//! `olo_system::face`: olo-faced looks, once each time the window takes
//! the keyboard), or the account password (PAM), each on a thread. The
//! sensor, the key and the camera are waited on only while the locked
//! window has the keyboard, so none is held from sudo or the lock screen,
//! and only in front of the computer (`olo_system::env::readers_here`:
//! not in a test session or on an agent's screen).

use crate::store::PasswordKey;
use olo_kit::Proxy;
use olo_system::{auth, fingerprint};
use zeroize::{Zeroize, Zeroizing};

/// Every check started while the panel has focus belongs to that
/// attempt, including a password retrieved by a security key.
pub struct Checked(u64, LockMsg);

#[derive(Clone)]
struct Attempt {
    id: u64,
    proxy: Proxy,
}

impl Attempt {
    fn send(&self, msg: LockMsg) {
        self.proxy.send(Checked(self.id, msg));
    }
}

pub enum LockMsg {
    Finger(fingerprint::Event),
    /// No sensor, no enrolled finger, or it failed.
    NoFinger,
    Password(Result<PasswordKey, auth::AuthError>),
    Unreadable(std::io::ErrorKind),
    /// A security key set up is plugged in and waits for a touch.
    KeyWaiting,
    /// The key's password, or why not.
    Key(Result<Zeroizing<String>, String>),
    /// How a look went.
    Face(olo_system::face::Look),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Finger {
    /// Not looked for yet.
    Idle,
    /// Verifying, with what to show.
    Listening(String),
    /// Unavailable: password only.
    Off,
}

pub enum Proof {
    Password(PasswordKey),
    Unreadable(std::io::ErrorKind),
    Biometric,
}

pub struct Lock {
    pub locked: bool,
    pub password: Zeroizing<String>,
    pub cached: bool,
    pub opening: bool,
    pub checking: bool,
    pub error: Option<String>,
    pub finger: Finger,
    stop: Option<fingerprint::Stop>,
    /// A touch of a security key waited for, and what to say of it.
    key: Option<olo_fido::Touch>,
    pub key_note: Option<String>,
    /// A look asked for since the window last took the keyboard.
    looked: bool,
    user: String,
    attempt: Attempt,
}

impl Lock {
    pub fn new(proxy: Proxy, locked: bool) -> Lock {
        let finger = if olo_system::env::finger_here() { Finger::Idle } else { Finger::Off };
        Lock {
            locked,
            password: Zeroizing::default(),
            cached: false,
            opening: false,
            checking: false,
            error: None,
            finger,
            stop: None,
            key: None,
            key_note: None,
            looked: false,
            user: auth::current_user().unwrap_or_default(),
            attempt: Attempt { id: 0, proxy },
        }
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    #[cfg(test)]
    pub fn checked(&self, message: LockMsg) -> Checked {
        Checked(self.attempt.id, message)
    }

    pub fn cancel(&mut self) {
        self.focus(false);
        self.error = None;
        self.password.zeroize();
        self.password.clear();
    }

    /// Listen for a finger, and wait for a key, while the locked window
    /// has the keyboard.
    pub fn focus(&mut self, focused: bool) {
        if !focused {
            self.attempt.id += 1;
            self.checking = false;
            self.key_note = None;
        }
        let focused = focused && !self.opening;
        match (focused && self.locked && self.cached, &self.stop) {
            (true, None) if self.finger != Finger::Off => self.start_fingerprint(),
            (false, Some(_)) => self.stop_fingerprint(),
            _ => {}
        }
        match (focused && self.locked, &self.key) {
            (true, None) if olo_system::env::key_here() => self.wait_for_key(),
            (false, Some(_)) => {
                self.key = None;
                self.key_note = None;
            }
            _ => {}
        }
        // A look, once each time it takes the keyboard (the camera's
        // light isn't on and off as the window is).
        if focused && self.locked && self.cached && !self.looked && olo_system::env::face_here() {
            self.looked = true;
            let proxy = self.attempt.clone();
            std::thread::Builder::new().name("face".into()).spawn(move || proxy.send(LockMsg::Face(olo_system::face::verify(3000)))).expect("thread");
        } else if !focused {
            self.looked = false;
        }
    }

    fn wait_for_key(&mut self) {
        let (p, proxy) = (self.attempt.clone(), self.attempt.clone());
        self.key = Some(olo_fido::touch(self.user.clone(), move || p.send(LockMsg::KeyWaiting), move |r| proxy.send(LockMsg::Key(r.map_err(|e| e.to_string())))));
    }

    fn start_fingerprint(&mut self) {
        let stop = fingerprint::Stop::default();
        self.stop = Some(stop.clone());
        let (user, proxy) = (self.user.clone(), self.attempt.clone());
        std::thread::Builder::new()
            .name("fingerprint".into())
            .spawn(move || {
                if !matches!(fingerprint::enrolled(&user), Ok(true)) {
                    proxy.send(LockMsg::NoFinger);
                    return;
                }
                let p = proxy.clone();
                if let Err(e) = fingerprint::verify(&user, &stop, move |e| p.send(LockMsg::Finger(e))) {
                    tracing::info!("fingerprint: {e}");
                    proxy.send(LockMsg::NoFinger);
                }
            })
            .expect("thread");
    }

    fn stop_fingerprint(&mut self) {
        if let Some(stop) = self.stop.take() {
            // fprintd's VerifyStop is a D-Bus call: not on the UI thread.
            std::thread::spawn(move || stop.stop());
        }
        if self.finger != Finger::Off {
            self.finger = Finger::Idle;
        }
    }

    pub fn submit(&mut self) {
        if !self.locked || self.checking || self.opening || self.password.is_empty() {
            return;
        }
        self.checking = true;
        self.error = None;
        let (user, password, proxy) = (self.user.clone(), std::mem::take(&mut self.password), self.attempt.clone());
        std::thread::Builder::new()
            .name("pam".into())
            .spawn(move || {
                proxy.send(match auth::check_password(&user, &password) {
                    Err(e) => LockMsg::Password(Err(e)),
                    Ok(()) => match olo_login_key::vault_salt(&crate::vault::path()) {
                        Ok(salt) => LockMsg::Password(Ok(olo_login_key::vault_key(password.as_bytes(), salt))),
                        Err(e) => LockMsg::Unreadable(e.kind()),
                    },
                });
            })
            .expect("thread");
    }

    /// A match starts an open. Only the store can finish it.
    pub fn message(&mut self, Checked(attempt, msg): Checked) -> Option<Proof> {
        if !self.locked || self.opening || self.attempt.id != attempt {
            return None;
        }
        match msg {
            LockMsg::Finger(fingerprint::Event::Match) => return Some(Proof::Biometric),
            LockMsg::Finger(fingerprint::Event::Ready { swipe }) => self.finger = Finger::Listening(if swipe { "Swipe your finger" } else { "Touch ID or enter your password" }.into()),
            LockMsg::Finger(fingerprint::Event::Retry(s)) => self.finger = Finger::Listening(s),
            LockMsg::Finger(fingerprint::Event::NoMatch) => self.finger = Finger::Listening(olo_kit::words::tr("Not recognised. Try again").into()),
            LockMsg::Finger(fingerprint::Event::Failed(_)) | LockMsg::NoFinger => {
                self.stop = None;
                self.finger = Finger::Off;
            }
            LockMsg::Unreadable(kind) => {
                self.checking = false;
                return Some(Proof::Unreadable(kind));
            }
            LockMsg::Password(Ok(key)) => {
                self.checking = false;
                return Some(Proof::Password(key));
            }
            LockMsg::Password(Err(e)) => {
                self.checking = false;
                self.error = Some(match e {
                    auth::AuthError::Denied(_) => olo_kit::words::tr("That password isn’t right.").into(),
                    told @ auth::AuthError::Told(..) => told.shown(olo_kit::words::tr("That password isn’t right.")),
                    other => other.to_string(),
                });
            }
            LockMsg::KeyWaiting => self.key_note = Some(olo_fido::TOUCH_OR_TYPE.into()),
            LockMsg::Key(Ok(password)) => {
                // Checked as one typed (a password changed since the key
                // was set up doesn't do).
                self.key_note = None;
                self.password.zeroize();
                self.password = password;
                self.submit();
            }
            LockMsg::Key(Err(why)) => {
                self.key = None;
                self.key_note = Some(olo_kit::tr!("{} Type your password.", why));
            }
            LockMsg::Face(olo_system::face::Look::Match) => return Some(Proof::Biometric),
            LockMsg::Face(olo_system::face::Look::NotYou) => self.key_note = Some(olo_kit::words::tr("Your face wasn’t recognised. Type your password.").into()),
            LockMsg::Face(_) => {}
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_match_keeps_passwords_locked_until_the_store_opens() {
        let mut lock = Lock::new(Proxy::new(|_| {}), true);
        let _ = lock.message(lock.checked(LockMsg::Finger(fingerprint::Event::Match)));
        assert!(lock.locked, "a fingerprint alone let requests through before the vault opened");
    }
}
