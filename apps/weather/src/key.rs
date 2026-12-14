//! The provider's API key, always in Passwords (Ben, 2026-11-14: "have the
//! app ask for an api key and store it in passwords, and also give the
//! user the option of providing a secret ref if they already have the key
//! stored in passwords that it will use"):
//! - **kept**: typed into Weather once, it's saved as a Password item of
//!   Weather's own ("Weather: tomorrow.io API key", `KeepSecret`) and read
//!   back by that title (`Secrets`), as DiskBackup keeps its key;
//! - **a reference**: `op://vault/item/[section/]field` to one already
//!   there, read with `Reference`, which Passwords answers once the
//!   person allows Weather that secret (asked once while Passwords runs).
//!   With 1Password chosen in Preferences ▸ Security ▸ Password Manager,
//!   the reference is read from the 1Password app instead
//!   (`onepassword::resolve_here`), which asks the person whether to
//!   allow Weather.
//!
//! Only the app waits for Passwords to be unlocked or asks 1Password. The
//! key is never written anywhere else; Weather holds it in memory while it
//! runs (zeroed when dropped).

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use olo_keychain::{Request, Response};
use olo_protocol::PasswordManager;

use crate::provider::{Error, Provider};

/// Where the key is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// None given yet.
    #[default]
    None,
    /// Weather's own Password item, by its title.
    Kept,
    /// A secret reference to one in Passwords already.
    Reference { reference: String },
}

/// The title of Weather's own item for `provider`'s key.
pub fn title(provider: &dyn Provider) -> String {
    format!("Weather: {} API key", provider.name())
}

/// Whether `text` is a secret reference Passwords can read.
pub fn is_reference(text: &str) -> bool {
    let t = text.trim();
    t.starts_with("op://") && t.trim_start_matches("op://").split('/').filter(|s| !s.is_empty()).count() >= 3
}

/// The password manager chosen in Preferences ▸ Security (blocking: a
/// round trip to app_server). Outside Olo, Olo Passwords.
pub fn manager_now() -> PasswordManager {
    olo_kit::settings::current().map(|s| s.security.passwords.manager).unwrap_or_default()
}

/// What a fetch says while it waits for the key from `source`.
pub fn waiting(source: &Source, manager: PasswordManager) -> &'static str {
    match source {
        Source::Reference { .. } if manager == PasswordManager::OnePassword => "Waiting for 1Password…",
        _ => "Waiting for Passwords…",
    }
}

/// The key, from Passwords, or a reference from 1Password when `manager`
/// is 1Password (blocking: either may ask to be unlocked, or whether
/// Weather may have it). A kept key is always Olo Passwords', where it
/// was kept.
pub fn read(provider: &dyn Provider, source: &Source, manager: PasswordManager) -> Result<Zeroizing<String>, Error> {
    let request = match source {
        Source::None => return Err(Error::NoKey),
        Source::Kept => Request::Secrets { title: title(provider) },
        Source::Reference { reference } if manager == PasswordManager::OnePassword => return from_onepassword(reference),
        // (Passwords asks the person the first time: Approve Always, kept.)
        Source::Reference { reference } => return olo_keychain::read_reference(reference, &format!("for {}’s forecasts", provider.name())).map_err(|e| Error::Key(e.to_string())),
    };
    answer(olo_keychain::call(&request), provider, source)
}

/// A reference's secret from the 1Password app, which asks the person
/// whether to allow Weather.
fn from_onepassword(reference: &str) -> Result<Zeroizing<String>, Error> {
    use onepassword::Error as E;
    match onepassword::resolve_here(reference.trim(), "Olo Weather", env!("CARGO_PKG_VERSION")).map(Zeroizing::new) {
        Ok(secret) if secret.trim().is_empty() => Err(Error::Key(olo_kit::words::tr("That secret is empty in 1Password.").into())),
        Ok(secret) => Ok(Zeroizing::new(secret.trim().to_owned())),
        Err(E::NoAccount) => Err(Error::Key(olo_kit::words::tr("Sign in to 1Password on this computer, then try again.").into())),
        Err(E::DesktopAppUnavailable) if onepassword::desktop::app_running() => {
            Err(Error::Key(olo_kit::words::tr("1Password is open but isn’t letting other apps in. In 1Password, turn on Settings ▸ Developer ▸ Integrate with other apps, then try again.").into()))
        }
        Err(E::DesktopAppUnavailable) => Err(Error::Key(olo_kit::words::tr("1Password isn’t running. Open it (and turn on Settings ▸ Developer ▸ Integrate with other apps), then try again.").into())),
        Err(E::ConnectionDropped) => Err(Error::Key(olo_kit::words::tr("1Password closed the connection. If it asked whether to allow Weather, choose Allow, then try again.").into())),
        Err(e) => Err(Error::Key(format!("1Password: {e}"))),
    }
}

/// A widget must never open an unlock or permission window. Older
/// servers reject these tags, so they cannot mistake them for an
/// interactive request. 1Password has no way to ask without that, so a
/// reference with 1Password chosen is left to the app.
pub fn background(provider: &dyn Provider, source: &Source, manager: PasswordManager) -> Result<Zeroizing<String>, Error> {
    let request = match source {
        Source::None => return Err(Error::NoKey),
        Source::Kept => Request::BackgroundSecrets { title: title(provider) },
        Source::Reference { .. } if manager == PasswordManager::OnePassword => return Err(Error::Key(olo_kit::words::tr("Open Weather to read its key from 1Password").into())),
        Source::Reference { reference } => Request::BackgroundReference { reference: reference.clone() },
    };
    match olo_keychain::call(&request) {
        Err(e @ olo_keychain::CallError::NotRunning) => Err(Error::PasswordsAbsent(olo_kit::tr!("Passwords can’t be reached ({}). Is it running?", e))),
        Ok(Response::Locked) => Err(Error::Locked),
        Ok(Response::Declined) => Err(Error::Key(olo_kit::words::tr("Open Weather to allow access to the key").into())),
        Ok(Response::Error { ref message }) if message.contains("unknown variant") => Err(Error::Key(olo_kit::words::tr("Update Passwords to use the Weather widget").into())),
        other => answer(other, provider, source),
    }
}

fn answer(reply: Result<Response, olo_keychain::CallError>, provider: &dyn Provider, source: &Source) -> Result<Zeroizing<String>, Error> {
    match reply {
        Ok(Response::Secrets { ref values }) => match values.iter().find(|v| !v.trim().is_empty()) {
            Some(v) => Ok(Zeroizing::new(v.trim().to_owned())),
            None if matches!(source, Source::Kept) => Err(Error::Key(olo_kit::tr!("Passwords has no “{}” item: give the key again in File ▸ Data Provider…", title(provider)))),
            None => Err(Error::Key(olo_kit::words::tr("That secret is empty in Passwords.").into())),
        },
        Ok(Response::Error { ref message }) => Err(Error::Key(format!("Passwords: {message}"))),
        Ok(Response::Locked) => Err(Error::Key(olo_kit::words::tr("Passwords is locked.").into())),
        Ok(Response::NotSetUp) => Err(Error::Key(olo_kit::words::tr("Passwords isn’t set up yet: open it to set it up, then try again.").into())),
        Ok(_) => Err(Error::Key(olo_kit::words::tr("Passwords answered something else.").into())),
        Err(e) => Err(Error::Key(olo_kit::tr!("Passwords can’t be reached ({}). Is it running?", e))),
    }
}

/// Keep `key` as Weather's own item in Passwords (blocking).
pub fn keep(provider: &dyn Provider, key: &str) -> Result<(), Error> {
    let request = Request::KeepSecret { title: title(provider), secret: key.trim().to_owned(), note: format!("Weather’s key for {}’s forecasts (kept here by Olo Weather).", provider.name()) };
    match olo_keychain::call(&request) {
        Ok(Response::Saved { .. }) => Ok(()),
        Ok(Response::Error { ref message }) => Err(Error::Key(format!("Passwords: {message}"))),
        Ok(Response::NotSetUp) => Err(Error::Key(olo_kit::words::tr("Passwords isn’t set up yet: open it to set it up, then try again.").into())),
        Ok(_) => Err(Error::Key(olo_kit::words::tr("Passwords didn’t keep the key.").into())),
        Err(e) => Err(Error::Key(olo_kit::tr!("Passwords can’t be reached ({}). Is it running?", e))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_are_told_from_keys() {
        assert!(is_reference("op://Personal/olo-env/wu9us5wz8znbi3jqpyu4yl21em/TOMORROW_API_KEY"));
        assert!(is_reference(" op://Private/tomorrow.io/credential "));
        assert!(!is_reference("op://Private/only-two"));
        assert!(!is_reference("abcdEFGH1234"));
        assert_eq!(title(&crate::tomorrow::TomorrowIo), "Weather: tomorrow.io API key");
    }

    /// With 1Password chosen, a reference is read from the 1Password app
    /// (a stand-in here), from whichever signed-in account has it, never
    /// from Olo Passwords. The widget leaves it to the app and asks
    /// 1Password nothing, since 1Password would ask the person.
    #[test]
    fn a_reference_is_read_from_the_chosen_manager() {
        use std::sync::atomic::Ordering;

        use onepassword::fake::{Fake, FakeAccount, UUID, local_account, sample};
        const CHILD: &str = "OLO_TEST_WEATHER_1PASSWORD";
        if std::env::var_os(CHILD).is_none() {
            let home = crate::test_dir::new("weather-1password");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env_clear()
                .env(CHILD, "1")
                .env("HOME", home.path())
                .env("TMPDIR", home.path())
                .env("XDG_RUNTIME_DIR", home.path())
                .env("OLO_KEYCHAIN_SOCKET", home.path().join("keys"))
                .env("OLO_1PASSWORD_DATA", home.path())
                .env("OLO_1PASSWORD_SOCKET", format!("olo-weather-test-{}", std::process::id()))
                .output()
                .unwrap();
            let report = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && report.contains("test result: ok. 1 passed;"), "{report}{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(75);
        std::thread::spawn(|| {
            std::thread::sleep(HANG_GUARD);
            std::process::exit(2);
        });
        // Two accounts signed in: the first (by name) has no vaults.
        let mut has_it = sample("Home");
        has_it.uuid = "OLOTESTACCOUNT000000002".into();
        let away = FakeAccount { account: "Away".into(), uuid: UUID.into(), vaults: Vec::new(), others: vec![has_it.clone()] };
        let data = std::path::PathBuf::from(std::env::var_os("OLO_1PASSWORD_DATA").unwrap());
        onepassword::accounts::write_fixture(&data.join("1password.sqlite"), &[local_account(&away), local_account(&has_it)]).unwrap();
        let app = Fake::start(&std::env::var("OLO_1PASSWORD_SOCKET").unwrap(), away).unwrap();

        let provider = &crate::tomorrow::TomorrowIo;
        let github = Source::Reference { reference: "op://Personal/GitHub/password".into() };
        assert_eq!(read(provider, &github, PasswordManager::OnePassword).unwrap().as_str(), "tusk-Ample-dimly-9-Rover");
        let missing = Source::Reference { reference: "op://Personal/Nowhere/password".into() };
        let refused = read(provider, &missing, PasswordManager::OnePassword).unwrap_err().to_string();
        assert!(refused.starts_with("1Password: "), "{refused}");

        let asked = app.requests.load(Ordering::SeqCst);
        let widget = background(provider, &github, PasswordManager::OnePassword).unwrap_err().to_string();
        assert_eq!(widget, "Open Weather to read its key from 1Password");
        assert_eq!(app.requests.load(Ordering::SeqCst), asked);

        // (Olo Passwords isn't running here.)
        let olo = read(provider, &github, PasswordManager::Olo).unwrap_err().to_string();
        assert!(olo.contains("Passwords can’t be reached"), "{olo}");
        assert_eq!(app.requests.load(Ordering::SeqCst), asked);
    }
}
