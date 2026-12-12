extern crate libc;
#[cfg(feature = "wayland")]
extern crate memmap2;

use std::{
    ffi::{c_void, CStr},
    ptr::NonNull,
    sync::OnceLock,
};

/// Olo: libxkbcommon's functions, each a function of the same name that
/// calls the library through a table of its symbols. The library is
/// opened (`dlopen`) when one of them is first called, not linked, so a
/// program that has this crate in it starts on a system without
/// libxkbcommon (Olo's Installer, which installs it). Where the library
/// or one of its functions is missing, the table isn't made: [`loaded`]
/// says why, it's said once on the error output, and every function
/// gives what the C function gives when it fails (a null pointer, 0), so
/// no keymap is ever made and nothing panics.
macro_rules! dl {
    ($(pub fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Table {
            $($name: unsafe extern "C" fn($($ty),*) $(-> $ret)?,)*
        }

        fn table() -> Result<&'static Table, &'static str> {
            static TABLE: std::sync::OnceLock<Result<Table, String>> = std::sync::OnceLock::new();
            TABLE
                .get_or_init(|| {
                    let made: Result<Table, String> = (|| {
                        let library = $crate::library()?;
                        Ok(Table {
                            // SAFETY: each symbol is libxkbcommon's function
                            // of that name, whose C signature the field's
                            // type is.
                            $($name: unsafe { library.function(const { $crate::c_name(concat!(stringify!($name), "\0")) })? },)*
                        })
                    })();
                    if let Err(e) = &made {
                        eprintln!("{e}");
                    }
                    made
                })
                .as_ref()
                .map_err(String::as_str)
        }

        /// Whether this table's functions could be found, or why not.
        pub(crate) fn loaded() -> Result<(), &'static str> {
            table().map(|_| ())
        }

        $(
            /// # Safety
            /// As libxkbcommon's function of the same name.
            pub unsafe fn $name($($arg: $ty),*) $(-> $ret)? {
                match table() {
                    Ok(t) => (t.$name)($($arg),*),
                    Err(_) => $crate::Failed::failed(),
                }
            }
        )*
    };
}

/// Whether libxkbcommon and every function of it this crate calls could
/// be found, or why not, said as a person can act on it.
pub fn loaded() -> Result<(), String> {
    xkb::ffi::loaded().and(xkb::ffi::compose::loaded()).map_err(str::to_owned)
}

/// What a function of libxkbcommon gives when it fails, given in its
/// place when the library couldn't be opened.
trait Failed {
    fn failed() -> Self;
}

impl Failed for () {
    fn failed() {}
}

impl<T> Failed for *mut T {
    fn failed() -> Self {
        std::ptr::null_mut()
    }
}

impl<T> Failed for *const T {
    fn failed() -> Self {
        std::ptr::null()
    }
}

impl Failed for u32 {
    fn failed() -> Self {
        0
    }
}

impl Failed for i32 {
    fn failed() -> Self {
        0
    }
}

impl Failed for xkb::ffi::xkb_log_level {
    fn failed() -> Self {
        xkb::ffi::xkb_log_level::CRITICAL
    }
}

/// A symbol's NUL-terminated name as a C string (made at compile time:
/// `dl!`'s names are literals).
const fn c_name(name: &'static str) -> &'static CStr {
    match CStr::from_bytes_with_nul(name.as_bytes()) {
        Ok(c) => c,
        Err(_) => panic!("a symbol's name ends with one NUL"),
    }
}

/// libxkbcommon, opened once and kept open for good: the handle dlopen
/// gave, never null.
struct Library(NonNull<c_void>);

// SAFETY: a handle dlopen gave may be used from any thread, and this one
// is never closed.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

impl Library {
    /// The library's function `name`, as `F`.
    ///
    /// # Safety
    /// `F` is the type of a function pointer to the C function of that
    /// name.
    unsafe fn function<F: Copy>(&self, name: &CStr) -> Result<F, String> {
        const { assert!(std::mem::size_of::<F>() == std::mem::size_of::<*mut c_void>()) };
        // SAFETY: the library's handle; a NUL-terminated name.
        let found = unsafe { libc::dlsym(self.0.as_ptr(), name.as_ptr()) };
        if found.is_null() {
            return Err(format!("libxkbcommon.so.0 has no {} ({}): it is older than Olo needs, so keys can't be read.", name.to_string_lossy(), dl_error()));
        }
        // SAFETY: a function's address, of the type the caller says.
        Ok(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&found) })
    }
}

/// libxkbcommon, opened the first time it's asked for, or why it couldn't
/// be.
fn library() -> Result<&'static Library, String> {
    static LIBRARY: OnceLock<Result<Library, String>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| {
            // SAFETY: a NUL-terminated name; the handle is kept for good.
            let handle = unsafe { libc::dlopen(c"libxkbcommon.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            NonNull::new(handle).map(Library).ok_or_else(|| format!("libxkbcommon.so.0 couldn't be opened ({}): install libxkbcommon, so keys can be read.", dl_error()))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn dl_error() -> String {
    // SAFETY: dlerror's string is read before any other dl call.
    let e = unsafe { libc::dlerror() };
    if e.is_null() { String::new() } else { unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned() }
}

pub mod xkb;
