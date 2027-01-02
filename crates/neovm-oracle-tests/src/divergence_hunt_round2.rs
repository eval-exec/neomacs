//! GNU Emacs 31.1 parity for Round 2 runtime behavioral divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `gnutls-ciphers` walks `gnutls_cipher_list` and interns each
/// library cipher name (`src/gnutls.c:2358-2376`).
#[test]
fn oracle_gnutls_ciphers_includes_camellia_256_gcm() {
    let form = r#"(and (assq 'CAMELLIA-256-GCM (gnutls-ciphers)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-digests` walks `gnutls_digest_list` and interns each
/// library digest name (`src/gnutls.c:2736-2751`).
#[test]
fn oracle_gnutls_digests_includes_md5() {
    let form = r#"(and (assq 'MD5 (gnutls-digests)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-digests` includes every digest returned by
/// `gnutls_digest_list` (`src/gnutls.c:2745-2751`).
#[test]
fn oracle_gnutls_digests_includes_streebog_512() {
    let form = r#"(and (assq 'STREEBOG-512 (gnutls-digests)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-hash-digest` accepts a digest name from `gnutls-digests`
/// and returns the unibyte digest (`src/gnutls.c:2865-2893`).
#[test]
fn oracle_gnutls_hash_digest_md5_of_abc() {
    let form = r#"(condition-case err
    (let ((digest (gnutls-hash-digest 'MD5 "abc")))
      (mapconcat (lambda (byte) (format "%02x" byte)) digest ""))
  (error (car err)))"#;
    let expect = expect_test::expect![[r#""OK \"900150983cd24fb0d6963f7d28e17f72\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-available-p` adds every GnuTLS extension name with id
/// below 100 (`src/gnutls.c:2996-3006`).
#[test]
fn oracle_gnutls_available_p_includes_alpn() {
    let form = r#"(and (memq 'ALPN (gnutls-available-p)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-available-p` records GnuTLS extension names, including
/// `Session Ticket` (`src/gnutls.c:2996-3006`).
#[test]
fn oracle_gnutls_available_p_includes_session_ticket() {
    let form = r#"(and (memq 'Session\ Ticket (gnutls-available-p)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// When `move-toolbar` is available, GNU binds
/// `[menu-bar options showhide showhide-tool-bar]` to the movable
/// tool-bar submenu (`lisp/menu-bar.el:1409-1413`).
#[test]
fn oracle_global_map_showhide_tool_bar_is_a_submenu() {
    let form = r#"(keymapp (lookup-key (current-global-map)
                    [menu-bar options showhide showhide-tool-bar]))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU's terminal coding menu item is enabled only when
/// `initial-window-system` is not one of the graphical systems
/// (`lisp/international/mule-cmds.el:90-94`).
#[test]
fn oracle_mouse_menu_terminal_coding_enable_matches_gnu_window_systems() {
    let form = r#"(and (string-match-p
           "(null (memq initial-window-system '(x w32 ns haiku pgtk android)))"
           (prin1-to-string (mouse-menu-bar-map)))
         t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
