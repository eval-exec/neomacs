//! GNU `ns_init_locale` (`src/nsterm.m:569-600`), read at a360712c9d.
//!
//! macOS sets no locale environment variables for an app launched from the
//! GUI, so GNU exports `LANG` from `NSLocale` before it initializes the C
//! locale, and Lisp derives `locale-coding-system`,
//! `default-process-coding-system` and `current-locale-environment` from it
//! (`set-locale-environment`, `lisp/international/mule-cmds.el`). Neomacs
//! seeds the same `LANG` (`ns_init_locale`, `crates/neomacs/src/main.rs`).

use crate::common::assert_oracle_parity_with_env;

/// The oracle harness pins `LANG` and `LC_ALL` canonically for
/// determinism (`CanonicalPin::Locale`), which would hide the GUI launch this
/// row is about: an empty `LANG` is the "not set" state both `ns_init_locale`
/// implementations read (`*lang == 0` in GNU, the empty filter in Neomacs),
/// and an empty `LC_ALL` is not the "C" value that skips the whole locale
/// block in `main`. Overriding the pin to empty on both arms makes the row
/// exercise the NS-derived path instead of the host's environment.
///
/// Both editors then run on the same host and read the same system locale, so
/// the row has no stored expectation: it is evidence in verify or live mode.
#[cfg(target_os = "macos")]
#[test]
fn macos_startup_locale_environment_matches_gnu() {
    assert_oracle_parity_with_env(
        r#"(list (getenv "LANG")
      locale-coding-system
      default-process-coding-system
      current-locale-environment
      current-language-environment
      (if noninteractive 'batch 'gui))"#,
        &[("LANG", "")],
    );
}
