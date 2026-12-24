//! What Poise asks of its own Vulkan driver through the environment, and apps do not get.
//!
//! Intel's driver (ANV, Mesa 26.3) packs allocations of up to 1 MB into blocks: one set for each
//! power of two and kind of memory, 2 MB each, and 8 MB for those of 1 MB. That pays for a game with
//! thousands of buffers. Poise has a few dozen, so most blocks stayed almost empty: 50 MB at rest,
//! where the pictures in them took 20. `no-slab` gives each allocation memory of its own size.

use std::ffi::{OsStr, OsString};

use poise_host::child_env::ORIG_PREFIX;

const VARIABLE: &str = "ANV_DEBUG";
const NO_SLAB: &str = "no-slab";

/// Asks the Vulkan driver not to pack small allocations. Other drivers do not read the variable.
///
/// # Safety
///
/// Changes the process environment: call it before any other thread starts, and before Vulkan is
/// loaded.
pub unsafe fn apply() {
    let before = std::env::var_os(VARIABLE);
    let marker = format!("{ORIG_PREFIX}{VARIABLE}");
    // The environment children get back (`poise_host::child_env`), unless a script has noted it.
    if std::env::var_os(&marker).is_none() {
        let mut orig = OsString::new();
        if let Some(before) = &before {
            orig.push("=");
            orig.push(before);
        }
        // SAFETY: the caller guarantees no other thread runs yet.
        unsafe { std::env::set_var(&marker, orig) };
    }
    // SAFETY: as above.
    unsafe { std::env::set_var(VARIABLE, with_no_slab(before.as_deref())) };
}

/// `before`, a list of options, and `no-slab`.
fn with_no_slab(before: Option<&OsStr>) -> OsString {
    let mut options = OsString::new();
    if let Some(before) = before.filter(|b| !b.is_empty()) {
        options.push(before);
        options.push(",");
    }
    options.push(NO_SLAB);
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_users_own_options_stay() {
        assert_eq!(with_no_slab(None), "no-slab");
        assert_eq!(with_no_slab(Some(OsStr::new(""))), "no-slab");
        assert_eq!(
            with_no_slab(Some(OsStr::new("no-sparse"))),
            "no-sparse,no-slab"
        );
    }

    #[test]
    fn apps_get_the_variable_back_as_it_was() {
        assert!(poise_host::child_env::SANITIZED_VARS.contains(&VARIABLE));
    }
}
