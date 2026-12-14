//! Checking a user's password through PAM, natively: libpam is loaded at
//! run time (only its runtime library is needed) and driven with a
//! conversation that answers the password prompt. Blocks (PAM sleeps on a
//! failure, two seconds by default): call it from a worker thread.
//!
//! The service is `olo-lock` if installed, else `password-auth`, a
//! password-only stack (fingerprints are read separately, over fprintd, so
//! a password never waits on the sensor), else `login`.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    path::Path,
};

const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_CONV_ERR: c_int = 19;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type ConvFn = unsafe extern "C" fn(c_int, *mut *const PamMessage, *mut *mut PamResponse, *mut c_void) -> c_int;

#[repr(C)]
struct PamConv {
    conv: ConvFn,
    appdata_ptr: *mut c_void,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// Wrong password (or account refused).
    Denied(String),
    /// Refused, and a PAM module of the stage that refused said something
    /// for the person (at most four messages of 200 characters, without
    /// control or direction marks).
    /// - `Said::Error`: its error message, why it refused (pam_nologin's
    ///   "System is going down", an account check's refusal): shown on
    ///   its own.
    /// - `Said::Notice`: notices given before the password was asked for
    ///   (pam_faillock says a lockout so: "The account is locked due to 3
    ///   failed logins. (10 minutes left to unlock)"; a "Touch your
    ///   device" preamble is one too): shown under the program's own
    ///   refusal, never instead of it, so a preamble can't hide a wrong
    ///   password and a lockout isn't taken for one.
    Told(Said, String),
    /// PAM couldn't be used at all.
    Unavailable(String),
}

/// What a module's words are ([`AuthError::Told`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    Error,
    Notice,
}

impl AuthError {
    /// What to show for a refusal: `refused` (the program's own words, in
    /// the person's language: "Incorrect password"), a module's error in
    /// its place, or its notices on the line under it.
    pub fn shown(&self, refused: &str) -> String {
        match self {
            AuthError::Told(Said::Error, said) => said.clone(),
            AuthError::Told(Said::Notice, said) => format!("{refused}\n{said}"),
            AuthError::Denied(_) | AuthError::Unavailable(_) => refused.to_owned(),
        }
    }
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::Denied(m) | AuthError::Told(_, m) | AuthError::Unavailable(m) => f.write_str(m),
        }
    }
}

struct Answers<'a> {
    user: &'a CStr,
    password: &'a CStr,
    /// What the stage under way (`pam_authenticate`, then
    /// `pam_acct_mgmt`, each from nothing) had said for the person: its
    /// modules' error messages, and their notices (`PAM_TEXT_INFO`)
    /// given before the password was asked for. A notice after the
    /// password (a greeting, a password soon to expire) isn't why a
    /// check failed, and is left out.
    errors: std::cell::RefCell<Vec<String>>,
    notices: std::cell::RefCell<Vec<String>>,
    /// Stays set across the account check. A greeting after the password
    /// can come from either stage.
    asked: std::cell::Cell<bool>,
}

/// The most of a module's words kept: how many messages, and how long
/// each (a module's text is its own, of any length).
const MOST_SAID: usize = 4;
const MOST_CHARS: usize = 200;

/// Collapse whitespace and direction marks as we decode. Only the
/// part that fits needs a buffer, even for a long or malformed notice.
fn cleaned(text: &CStr) -> String {
    let chars = text.to_bytes().utf8_chunks().flat_map(|chunk| chunk.valid().chars().chain((!chunk.invalid().is_empty()).then_some(char::REPLACEMENT_CHARACTER)));
    let mut out = String::new();
    let mut space = false;
    let mut count = 0;
    for c in chars {
        if c.is_whitespace() || c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            space = !out.is_empty();
            continue;
        }
        if count + usize::from(space) >= MOST_CHARS {
            if count == MOST_CHARS {
                out.pop();
            }
            out.push('…');
            break;
        }
        if space {
            out.push(' ');
            count += 1;
            space = false;
        }
        out.push(c);
        count += 1;
    }
    out
}

/// PAM frees the responses with free(), so they must come from malloc.
unsafe extern "C" fn converse(n: c_int, msgs: *mut *const PamMessage, resp: *mut *mut PamResponse, data: *mut c_void) -> c_int {
    if n <= 0 || msgs.is_null() || resp.is_null() || data.is_null() {
        return PAM_CONV_ERR;
    }
    // SAFETY: PAM hands us n messages and a slot for n responses; `data` is
    // the Answers we passed to pam_start, alive for the whole call.
    unsafe {
        let answers = &*(data as *const Answers);
        let out = libc::calloc(n as usize, std::mem::size_of::<PamResponse>()) as *mut PamResponse;
        if out.is_null() {
            return PAM_BUF_ERR;
        }
        for i in 0..n as usize {
            // Linux-PAM passes an array of pointers to messages.
            let m = *msgs.add(i);
            let reply = match (*m).msg_style {
                PAM_PROMPT_ECHO_OFF => {
                    answers.asked.set(true);
                    Some(answers.password)
                }
                PAM_PROMPT_ECHO_ON => Some(answers.user),
                // Words for the person that say why if refused.
                PAM_ERROR_MSG | PAM_TEXT_INFO if !(*m).msg.is_null() => {
                    let kept = match (*m).msg_style {
                        PAM_ERROR_MSG => Some(&answers.errors),
                        _ if !answers.asked.get() => Some(&answers.notices),
                        _ => None,
                    };
                    if let Some(kept) = kept
                        && kept.borrow().len() < MOST_SAID
                    {
                        let text = cleaned(CStr::from_ptr((*m).msg));
                        if !text.is_empty() {
                            kept.borrow_mut().push(text);
                        }
                    }
                    None
                }
                _ => None,
            };
            if let Some(text) = reply {
                (*out.add(i)).resp = libc::strdup(text.as_ptr());
            }
        }
        *resp = out;
    }
    PAM_SUCCESS
}

struct Pam {
    lib: libloading::Library,
}

type StartFn = unsafe extern "C" fn(*const c_char, *const c_char, *const PamConv, *mut *mut c_void) -> c_int;
type StartConfdirFn = unsafe extern "C" fn(*const c_char, *const c_char, *const PamConv, *const c_char, *mut *mut c_void) -> c_int;
type HandleFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type StrErrorFn = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char;

impl Pam {
    fn load() -> Result<Pam, AuthError> {
        // SAFETY: loading the system's libpam runs no foreign initialisers
        // beyond its own.
        let lib = unsafe { libloading::Library::new("libpam.so.0") }.map_err(|e| AuthError::Unavailable(format!("libpam: {e}")))?;
        Ok(Pam { lib })
    }

    fn sym<T: Copy>(&self, name: &[u8]) -> Result<T, AuthError> {
        // SAFETY: each name is looked up with its documented C signature.
        unsafe { self.lib.get::<T>(name).map(|s| *s) }.map_err(|e| AuthError::Unavailable(format!("libpam: {e}")))
    }
}

pub fn service() -> &'static str {
    for s in ["olo-lock", "password-auth"] {
        if Path::new("/etc/pam.d").join(s).exists() || Path::new("/usr/lib/pam.d").join(s).exists() {
            return s;
        }
    }
    "login"
}

/// Check `password` for `user`. Ok means PAM authenticated the user and
/// their account is usable.
pub fn check_password(user: &str, password: &str) -> Result<(), AuthError> {
    // Debug builds only: a private PAM service for automated lock-screen
    // tests (OLO_PAM_CONFDIR holding OLO_PAM_SERVICE).
    #[cfg(debug_assertions)]
    if let (Some(dir), Ok(svc)) = (std::env::var_os("OLO_PAM_CONFDIR"), std::env::var("OLO_PAM_SERVICE")) {
        return check(&svc, Some(Path::new(&dir)), user, password);
    }
    check(service(), None, user, password)
}

/// With `confdir`, the service is read from there instead of /etc/pam.d
/// (`pam_start_confdir`, for tests).
fn check(service: &str, confdir: Option<&Path>, user: &str, password: &str) -> Result<(), AuthError> {
    let pam = Pam::load()?;
    let authenticate: HandleFn = pam.sym(b"pam_authenticate\0")?;
    let acct_mgmt: HandleFn = pam.sym(b"pam_acct_mgmt\0")?;
    let end: HandleFn = pam.sym(b"pam_end\0")?;
    let strerror: StrErrorFn = pam.sym(b"pam_strerror\0")?;

    let bad = |_| AuthError::Denied("Invalid characters".into());
    let (c_user, c_pass, c_service) = (CString::new(user).map_err(bad)?, CString::new(password).map_err(bad)?, CString::new(service).map_err(bad)?);
    let answers = Answers { user: &c_user, password: &c_pass, errors: Default::default(), notices: Default::default(), asked: Default::default() };
    let conv = PamConv { conv: converse, appdata_ptr: &answers as *const Answers as *mut c_void };
    let mut handle: *mut c_void = std::ptr::null_mut();
    // SAFETY: the strings, conversation and answers outlive the handle,
    // which pam_end releases on every path.
    unsafe {
        let r = match confdir {
            None => pam.sym::<StartFn>(b"pam_start\0")?(c_service.as_ptr(), c_user.as_ptr(), &conv, &mut handle),
            Some(dir) => {
                let dir = CString::new(dir.as_os_str().as_encoded_bytes()).map_err(bad)?;
                pam.sym::<StartConfdirFn>(b"pam_start_confdir\0")?(c_service.as_ptr(), c_user.as_ptr(), &conv, dir.as_ptr(), &mut handle)
            }
        };
        if r != PAM_SUCCESS || handle.is_null() {
            return Err(AuthError::Unavailable(format!("pam_start failed ({r})")));
        }
        let mut r = authenticate(handle, 0);
        if r == PAM_SUCCESS {
            // Only the account check can explain an account refusal.
            answers.errors.borrow_mut().clear();
            answers.notices.borrow_mut().clear();
            r = acct_mgmt(handle, 0);
        }
        let message = if r == PAM_SUCCESS {
            String::new()
        } else {
            let p = strerror(handle, r);
            if p.is_null() { format!("error {r}") } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
        };
        end(handle, r);
        if r == PAM_SUCCESS {
            return Ok(());
        }
        // The refusing stage's error first; its notices only where it gave
        // none.
        let (errors, notices) = (answers.errors.borrow().join(" "), answers.notices.borrow().join(" "));
        if !errors.is_empty() {
            Err(AuthError::Told(Said::Error, errors))
        } else if !notices.is_empty() {
            Err(AuthError::Told(Said::Notice, notices))
        } else {
            Err(AuthError::Denied(message))
        }
    }
}

/// The user running this process. (Its own copy of the entry, whatever
/// thread asks: [`crate::accounts::passwd`].)
pub fn current_user() -> Option<String> {
    // SAFETY: getuid has no preconditions.
    crate::accounts::passwd(crate::accounts::Key::Uid(unsafe { libc::getuid() }))?.name
}

/// The user's full name from the GECOS field, if set. (Its own copy of
/// the entry, whatever thread asks: [`crate::accounts::passwd`].)
pub fn full_name(user: &str) -> Option<String> {
    let c = CString::new(user).ok()?;
    let gecos = crate::accounts::passwd(crate::accounts::Key::Name(&c))?.gecos?;
    let name = gecos.split(',').next().unwrap_or("").trim().to_owned();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wrong password is refused (and PAM's delay is paid once).
    #[test]
    #[ignore]
    fn live_wrong_password() {
        let user = current_user().unwrap();
        let r = check_password(&user, "definitely not the password");
        eprintln!("service {}: {r:?}", service());
        // (A lockout of the host's pam_faillock says so.)
        assert!(matches!(r, Err(AuthError::Denied(_) | AuthError::Told(..))));
    }

    /// The whole conversation, against private services: one that checks
    /// the password the module was asked for, one that refuses.
    #[test]
    fn conversation_with_private_services() {
        let scratch = crate::test_dir::new("pam-");
        let dir = scratch.path();
        std::fs::write(dir.join("allow"), "auth required pam_permit.so\naccount required pam_permit.so\n").unwrap();
        std::fs::write(dir.join("deny"), "auth required pam_deny.so\naccount required pam_permit.so\n").unwrap();
        // pam_exec asks for the password through our conversation and
        // pipes it to a script that knows the right one.
        let script = dir.join("check.sh");
        std::fs::write(&script, "#!/bin/sh\nread -r p\n[ \"$p\" = \"open sesame\" ]\n").unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("exec"), format!("auth required pam_exec.so expose_authtok quiet {}\naccount required pam_permit.so\n", script.display())).unwrap();
        let user = current_user().unwrap();
        assert_eq!(check("allow", Some(dir), &user, "pw"), Ok(()));
        assert!(matches!(check("deny", Some(dir), &user, "pw"), Err(AuthError::Denied(_))));
        assert!(matches!(check("allow", Some(dir), &user, "nul\0inside"), Err(AuthError::Denied(_))));
        assert_eq!(check("exec", Some(dir), &user, "open sesame"), Ok(()));
        assert!(matches!(check("exec", Some(dir), &user, "open sesame!"), Err(AuthError::Denied(_))));
        // Notices and errors from modules, as pam_exec prints them
        // (`stdout`: notices, PAM_TEXT_INFO) and pam_nologin says its
        // file (an error, PAM_ERROR_MSG): a preamble before the password,
        // a refusal's error, an account refused after a password checked.
        let notice = |name: &str, text: &str, then_fail: bool| {
            let path = dir.join(format!("{name}.sh"));
            std::fs::write(&path, format!("#!/bin/sh\nprintf '%s\\n' '{text}'\nexit {}\n", u8::from(then_fail))).unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            path
        };
        let touch = notice("touch", "Touch your device", false);
        let nologin = dir.join("nologin");
        std::fs::write(&nologin, "Not today.\n").unwrap();
        let service = |name: &str, lines: &[String]| std::fs::write(dir.join(name), lines.join("\n") + "\n").unwrap();
        let preamble = format!("auth optional pam_exec.so stdout quiet {}", touch.display());
        let password = format!("auth required pam_exec.so expose_authtok quiet {}", script.display());
        let permit = "account required pam_permit.so".to_owned();
        service("preamble", &[preamble.clone(), password.clone(), permit.clone()]);
        // A preamble and a wrong password: the refusal stays, the notice
        // under it.
        let refused = check("preamble", Some(dir), &user, "wrong").unwrap_err();
        assert_eq!(refused, AuthError::Told(Said::Notice, "Touch your device".into()));
        assert_eq!(refused.shown("Incorrect password"), "Incorrect password\nTouch your device");
        // The right password with notices: let in.
        assert_eq!(check("preamble", Some(dir), &user, "open sesame"), Ok(()));
        // A preamble, then a module's error: the error, alone.
        service("error", &[preamble.clone(), format!("auth requisite pam_nologin.so file={}", nologin.display()), password.clone(), permit.clone()]);
        assert_eq!(check("error", Some(dir), &user, "open sesame"), Err(AuthError::Told(Said::Error, "Not today.".into())));
        // The password checked with a notice, the account then refused:
        // only the account's error.
        service("account", &[preamble.clone(), password.clone(), format!("account required pam_nologin.so file={}", nologin.display())]);
        assert_eq!(check("account", Some(dir), &user, "open sesame"), Err(AuthError::Told(Said::Error, "Not today.".into())));
        // A silent account refusal must also clear the earlier notice.
        let deny = "account required pam_deny.so".to_owned();
        service("silent", &[preamble.clone(), password.clone(), deny.clone()]);
        assert!(matches!(check("silent", Some(dir), &user, "open sesame"), Err(AuthError::Denied(_))));
        // An account notice is useful only before the first password prompt.
        let later = notice("later", "Try again later.", false);
        let account = format!("account optional pam_exec.so stdout quiet {}", later.display());
        service("without-prompt", &["auth required pam_permit.so".into(), account.clone(), deny.clone()]);
        assert_eq!(check("without-prompt", Some(dir), &user, "pw"), Err(AuthError::Told(Said::Notice, "Try again later.".into())));
        service("with-prompt", &[password.clone(), account, deny]);
        assert!(matches!(check("with-prompt", Some(dir), &user, "open sesame"), Err(AuthError::Denied(_))));
        // A notice after the password (a greeting) is no reason.
        let after = dir.join("after.sh");
        std::fs::write(&after, "#!/bin/sh\nread -r p\necho 'Welcome back.'\nexit 1\n").unwrap();
        std::fs::set_permissions(&after, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        service("after", &[format!("auth requisite pam_exec.so expose_authtok stdout quiet {}", after.display()), permit.clone()]);
        assert!(matches!(check("after", Some(dir), &user, "open sesame"), Err(AuthError::Denied(_))), "a notice after the password isn't a reason");
        // A module's text cleaned: no control or direction marks, cut short.
        let long = format!("Locked\u{061c}until\u{202e}noon {}", "x".repeat(400));
        let noisy = notice("noisy", &long, true);
        service("noisy", &[format!("auth requisite pam_exec.so stdout quiet {}", noisy.display()), permit.clone()]);
        let Err(AuthError::Told(Said::Notice, said)) = check("noisy", Some(dir), &user, "pw") else { panic!("the notice wasn't kept") };
        assert!(said.starts_with("Locked until noon ") && said.ends_with('…') && said.chars().count() == MOST_CHARS);
        // pam_faillock itself, with a tally and settings of the test's own
        // (not the host's faillock.conf): a wrong password is wrong, and
        // locks the account at one; the next try, the right password too,
        // is refused with its notices, in whatever language it speaks.
        let faillock = ["/usr/lib/security", "/usr/lib64/security", "/lib/security", "/lib64/security", "/lib/x86_64-linux-gnu/security"].iter().any(|d| Path::new(d).join("pam_faillock.so").exists());
        if faillock {
            let tally = dir.join("tally");
            std::fs::create_dir(&tally).unwrap();
            std::fs::write(dir.join("faillock.conf"), "").unwrap();
            let opts = format!("conf={} dir={} deny=1 unlock_time=600", dir.join("faillock.conf").display(), tally.display());
            service(
                "lockout",
                &[
                    format!("auth required pam_faillock.so preauth {opts}"),
                    format!("auth [success=1 default=bad] pam_exec.so expose_authtok quiet {}", script.display()),
                    format!("auth [default=die] pam_faillock.so authfail {opts}"),
                    format!("auth sufficient pam_faillock.so authsucc {opts}"),
                    permit.clone(),
                ],
            );
            assert!(matches!(check("lockout", Some(dir), &user, "wrong"), Err(AuthError::Denied(_))), "a wrong password is only wrong");
            assert!(matches!(check("lockout", Some(dir), &user, "open sesame"), Err(AuthError::Told(Said::Notice, ref said)) if !said.is_empty()), "the lockout said");
        } else {
            eprintln!("pam_faillock isn't installed here: its lockout isn't checked");
        }
    }

    #[test]
    fn users() {
        assert!(current_user().is_some());
    }
}
