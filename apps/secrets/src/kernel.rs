//! The store's key kept for the login in the kernel's keyring (the
//! session's: keyrings(7)), so olo-secrets started again (an upgrade, a
//! crash) opens the store without GNOME Keyring, which has quit by then
//! and would ask for the password to start again. Only the person's own
//! processes of this login can read it, as they could read olo-secrets'
//! memory. Named by the store's path; invalidated on handing back.

use std::ffi::CString;

use zeroize::Zeroizing;

const KEY_SPEC_SESSION_KEYRING: libc::c_long = -3;
const KEYCTL_SEARCH: libc::c_long = 10;
const KEYCTL_READ: libc::c_long = 11;
const KEYCTL_INVALIDATE: libc::c_long = 21;

fn description(store: &std::path::Path) -> Option<CString> {
    CString::new(format!("olo-secrets:{}", store.display())).ok()
}

fn find(desc: &CString) -> Option<libc::c_long> {
    // SAFETY: keyctl(KEYCTL_SEARCH) with NUL-terminated strings.
    let id = unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_SEARCH, KEY_SPEC_SESSION_KEYRING, c"user".as_ptr(), desc.as_ptr(), 0 as libc::c_long) };
    (id > 0).then_some(id)
}

/// The key kept for the store at `store`, if there is one.
pub fn get(store: &std::path::Path) -> Option<Zeroizing<[u8; 32]>> {
    let id = find(&description(store)?)?;
    let mut key = Zeroizing::new([0u8; 32]);
    // SAFETY: keyctl(KEYCTL_READ) into a 32-byte buffer.
    let n = unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_READ, id, key.as_mut_ptr(), 32 as libc::c_long) };
    (n == 32).then_some(key)
}

/// Keep `key` for the store at `store` (replacing one kept before).
pub fn put(store: &std::path::Path, key: &[u8; 32]) -> bool {
    let Some(desc) = description(store) else { return false };
    // SAFETY: add_key with NUL-terminated strings and a 32-byte payload.
    let id = unsafe { libc::syscall(libc::SYS_add_key, c"user".as_ptr(), desc.as_ptr(), key.as_ptr(), 32 as libc::size_t, KEY_SPEC_SESSION_KEYRING) };
    id > 0
}

/// The key the login password gave (pam_olo_keyring put it in this
/// login's session keyring), taken: read once, then gone from there.
pub fn take_login_key() -> Option<Zeroizing<[u8; 32]>> {
    let desc = CString::new(olo_login_key::KEY_NAME).ok()?;
    let id = find(&desc)?;
    let mut key = Zeroizing::new([0u8; 32]);
    // SAFETY: keyctl(KEYCTL_READ) into a 32-byte buffer, then
    // KEYCTL_INVALIDATE on the key found.
    let n = unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_READ, id, key.as_mut_ptr(), 32 as libc::c_long) };
    unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_INVALIDATE, id) };
    (n == 32).then_some(key)
}

/// Forget the key kept for the store at `store` (the tests' own clearing
/// up: nothing else lets a key go before the session ends).
#[cfg(test)]
fn forget(store: &std::path::Path) {
    if let Some(id) = description(store).and_then(|d| find(&d)) {
        // SAFETY: keyctl(KEYCTL_INVALIDATE) on a key we found.
        unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_INVALIDATE, id) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn kept_and_forgotten() {
        const CHILD: &str = "OLO_SECRETS_TEST_KEYRING_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "kernel::tests::kept_and_forgotten", "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .stderr(std::process::Stdio::inherit())
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("1 passed"), "{said}");
            return;
        }

        // Even the first lookup must use the child's own session keyring.
        // SAFETY: KEYCTL_JOIN_SESSION_KEYRING with a null name creates a fresh anonymous keyring.
        let ring = unsafe { libc::syscall(libc::SYS_keyctl, 1 as libc::c_long, std::ptr::null::<libc::c_char>()) };
        if ring < 0 {
            let error = std::io::Error::last_os_error();
            if matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EPERM | libc::EACCES)) {
                eprintln!("not tried: cannot create a private session keyring: {error}");
                return;
            }
            panic!("cannot create a private session keyring: {error}");
        }
        assert!(ring > 0, "the kernel returned an invalid keyring ID");
        let dir = crate::test_dir::new("key-");
        let store = dir.path().join("secrets.store");
        assert!(super::get(&store).is_none());
        assert!(super::put(&store, &[7; 32]));
        assert_eq!(super::get(&store).as_deref(), Some(&[7u8; 32]));
        assert!(super::put(&store, &[8; 32]));
        assert_eq!(super::get(&store).as_deref(), Some(&[8u8; 32]));
        super::forget(&store);
        assert!(super::get(&store).is_none());

        // The store key survives a restart. The login key must be consumed on its first read.
        let name = std::ffi::CString::new(olo_login_key::KEY_NAME).unwrap();
        let login = [9u8; 32];
        // SAFETY: add_key reads a NUL-terminated type and name and the 32 bytes of login.
        assert!(unsafe { libc::syscall(libc::SYS_add_key, c"user".as_ptr(), name.as_ptr(), login.as_ptr(), login.len(), ring) } > 0);
        assert_eq!(super::take_login_key().as_deref(), Some(&login));
        assert!(super::take_login_key().is_none(), "the login key was still there after use");
    }
}
