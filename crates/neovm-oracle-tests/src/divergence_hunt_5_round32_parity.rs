//! GNU Emacs 31.1 parity for runtime divergences, round 32.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `make-process` (`src/process.c:1812-1819`) creates a separate
/// stderr process.  `internal-default-process-sentinel`
/// (`src/process.c:7947-7998`) inserts `"Process NAME finished\n"`
/// (`src/process.c:818-819`).  When stdout and stderr share a buffer,
/// GNU records the stderr process first.
#[test]
fn oracle_make_process_shared_stderr_records_stderr_sentinel_first() {
    let form = r#"(let* ((buf (generate-new-buffer " *hs3*"))
       (p (make-process :name "hs3" :buffer buf :command '("true") :stderr buf)))
  (while (process-live-p p) (accept-process-output p 0.2))
  (sit-for 0.2)
  (with-current-buffer buf (buffer-string)))"#;
    let expect = expect_test::expect![[
        r#""OK \"\\nProcess hs3 stderr finished\\n\\nProcess hs3 finished\\n\"""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_defined_p` (`src/xfns.c:5581-5587`) calls
/// `decode_window_system_frame` (`src/frame.c:125-127`), which
/// `check_window_system` (`src/frame.c:133-140`) uses to signal
/// `"Window system frame should be used"` on a TTY frame.
#[test]
fn oracle_xw_color_defined_p_signals_on_tty_frame() {
    let form = r#"(condition-case err (xw-color-defined-p "red") (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_hash_digest` (`src/gnutls.c:2890-2896`) looks up
/// DIGEST-METHOD in `gnutls-digests`.  The attested linux-gtk3 GnuTLS
/// lists `MD5`, so hashing `"abc"` succeeds.
#[test]
fn oracle_gnutls_hash_digest_md5_abc_is_rfc1321() {
    let form = r#"(condition-case err
    (mapconcat (lambda (b) (format "%02x" b))
               (gnutls-hash-digest 'MD5 "abc") "")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \"900150983cd24fb0d6963f7d28e17f72\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_hash_mac` (`src/gnutls.c:2800-2806`) looks up
/// HASH-METHOD in `gnutls-macs`.  The attested linux-gtk3 GnuTLS lists
/// `MD5`, so HMAC-MD5 of `"abc"` with key `"k"` succeeds.
#[test]
fn oracle_gnutls_hash_mac_md5_abc_is_rfc2104() {
    let form = r#"(condition-case err
    (mapconcat (lambda (b) (format "%02x" b))
               (gnutls-hash-mac 'MD5 "k" "abc") "")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \"75972c9c6569f2f407752ddb02ac79de\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finotify_add_watch` (`src/inotify.c:471-475`) returns
/// `(DESCRIPTOR . ID)` from `add_watch` (`src/inotify.c:247`).  The
/// first watch in a fresh `--batch` process uses the kernel descriptor
/// `1` and GNU watch id `0`.
#[test]
fn oracle_inotify_add_watch_first_descriptor_is_one() {
    let form = r#"(inotify-add-watch "/tmp" t #'ignore)"#;
    let expect = expect_test::expect![[r#""OK (1 . 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_display_color_p` (`src/xfns.c:5613-5617`) calls
/// `check_x_display_info`.  With no X display, that helper signals
/// `"X windows are not in use or not initialized"` (`src/xfns.c:185`).
#[test]
fn oracle_xw_display_color_p_signals_without_x_display() {
    let form = r#"(condition-case err (xw-display-color-p) (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"X windows are not in use or not initialized\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ffont_face_attributes` (`src/font.c:4308-4309`) calls
/// `signal_error` for a non-font.  `signal_error` (`src/eval.c:2105-2110`)
/// wraps a non-list argument with `list1`, so the error data is just
/// `"Invalid font object"`.
#[test]
fn oracle_font_face_attributes_nil_signals_invalid_font_object() {
    let form = r#"(condition-case err (font-face-attributes nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid font object\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU registers `play-sound-internal` only under `HAVE_SOUND`
/// (`src/emacs.c:2349-2350`, `src/sound.c:1428`).  The attested
/// linux-gtk3 oracle was configured `--with-sound=no`, so the name is
/// unbound.
#[test]
fn oracle_play_sound_internal_is_unbound_without_sound() {
    let form = r#"(fboundp 'play-sound-internal)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
