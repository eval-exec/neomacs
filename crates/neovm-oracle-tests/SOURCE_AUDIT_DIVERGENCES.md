# Source-audit divergences — GNU src/*.c vs neovm-core

Found by direct source-level comparison (not blind runtime probing). These are
higher-confidence than the blind scans because each traces to a specific
algorithmic difference in the Rust implementation.

## Run them
```bash
cargo nextest run -p neovm-oracle-tests -E \
  'test(/div_ac_/)|test(/div_ae_/)|test(/div_af_/)|test(/div_ar_/)|test(/div_aq_/)|test(/div_acf_/)|test(/div_cf_cp_/)' --no-fail-fast
```

## Theme A — case-fold-search missing the upper UTF-8 lead-byte range (~28)
**Root cause**: Neomacs case-fold-search equivalence only covers 2-byte UTF-8
chars whose lead byte is the *lower* of the pair (CE for Greek, D0 for
Cyrillic). Chars whose lead byte is the *upper* half (**CF**, **D1**) are
NOT folded. So lowercase never case-fold-matches its uppercase for those.

- Greek π–ω (CF range, 9 chars): πρστυφχψω → ΠΡΣΤΥΦΧΨΩ. Greek α–ο fold OK.
- Cyrillic р–я (D1 range, 16 chars): рстуфхцчшщъыьэюя → РСТ...Я. Cyrillic а–п fold OK.
- `div_cf_cp_*` matrix (56 tests, 25 fail), `div_acf_sigma_lower_to_upper`,
  `div_acf_omega_lower_to_upper`, `div_acf_cyrillic_lower_to_upper`.
- Reverse (Σ→σ, Α→α) works; only the lowercase→uppercase direction breaks.

## Theme B — case-symbols-as-words / special casing (2)
- `(let ((case-symbols-as-words t)) (capitalize "foo_bar baz"))` → Neomacs
  `"Foo_Bar Baz"` vs GNU `"Foo_bar baz"`. Neomacs uses is_alphanumeric() not
  the syntax table. (`div_ac_case_symbols_as_words`)
- Greek final sigma: `(downcase "ΑΣ")` → `"ασ"` (Neomacs) vs `"ας"` (GNU);
  misses the trailing-Σ→ς rule. (`div_ac_greek_final_sigma_downcase`)

## Theme C — current-column ignores `display` text property (1)
- `(with-temp-buffer (insert "x") (put-text-property 1 2 'display "abc") (current-column))`
  → 1 (Neomacs) vs 3 (GNU). Column accounting ignores the display glyph.
  (`div_ae_current_column_ignores_display`)

## Theme D — error-message quote style (curly vs straight) (~3)
- GNU renders quoted error text with curly quotes ‘…’ (via `format-message`
  backtick→‘ conversion) in some C-level error paths; Neomacs emits straight
  quotes/ASCII. `format-message` itself IS implemented correctly — only the
  internal error-signal path differs.
  (`div_aq_error_message_quote_style`, `div_ar_replace_match_*`)

## Coverage confirmed faithful by the audit (over-predicted)
The audits flagged many candidates that turned out to work: case-table IS
honored, char-width-table mutation honored, `with-case-table`/`filter-buffer-
substring`/`format-spec` all present, format `%d`-on-float/`%05.2d`/`%4c`/`%.0g`
correct, `selective-display` count-lines, `position-bytes` narrowing, field
stickiness, mark-marker relocation, `expand-file-name` (../.., //, trailing),
`directory-files` dot handling, marker relocation over multibyte, regex
backrefs/shy-groups/intervals/non-greedy/word-boundaries/`\ca`/`\&`/`\1`.

## Theme E — display/indent column accounting ignores display constructs (6)
- `current-column` / `move-to-column` ignore the `display` text property
  (glyph width), `display` slice/multi-glyph, `buffer-display-table` glyph
  replacement, and composition (multi-char → one glyph). Root: neovm-core
  indent.rs scan_for_column vs GNU indent.c current_column_1.
  `div_adisp_*` tests (12 tests, 6 fail). Invisible text, `display (height)`,
  and tabs are handled correctly (controls pass).

## Files
`divergence_audit_{casefiddle,editfns,fileio,regex,quotes_casefold}.rs`,
`divergence_casefold_matrix.rs`.

## GNU-UNDEFINED — `find-font`/`list-fonts` with a named OpenType LANGSYS

Not a parity row: GNU Emacs 31.1 reads out of bounds here, so there is no
GNU result to compare against.

- Form: `(find-font (font-spec :otf '(arab "ZZZ " (init))))` (a named
  language system, as opposed to nil or only feature lists).
- GNU path: `font_list_entities` -> `ftfont_list` -> `hbotf_check_features`
  (`src/ftfont.c:3054-3066`). When `language_tag != 0`, the language-tag scan
  is bounded by `script_count` but indexes `language_tags`, and the resulting
  out-of-range `language_index` reaches HarfBuzz. The attested 31.1 oracle
  segfaults on the form.
- Contract Neomacs implements: the named language system must exist in the
  table being checked; if it does, its own feature list is used, otherwise no
  font matches. This is the behaviour of `font_check_otf_features`
  (`src/font.c:2358-2395`) and the clear intent of `hbotf_check_features`.
- Neo-only regressions:
  `neomacs_layout_engine::font::resolver::otf_fixture_tests::otf_named_langsys_form_matches_without_crashing`
  and
  `neovm_display::emacs_core::font::tests::find_font_named_langsys_request_neither_errors_nor_crashes`.
- Do not file upstream; the lead is raising this with the user.

## GNU-UNDEFINED — Mule DOS lookahead rewinds into an internal byte8 continuation

This is a diagnosed GNU source precondition violation, not a normative parity
row. Only this witness is excluded from the ordinary Mule matrix.
The input is a valid multibyte Lisp string: 16367 ASCII characters, CR, then
one raw byte8 FF represented internally by `C1 BF`.

```elisp
(let* ((source (concat (make-string 16367 ?a) (string ?\r)
                       (string (unibyte-char-to-multibyte #xff))))
       (decoded (decode-coding-string source 'emacs-mule-dos)))
  (list (multibyte-string-p source) (length source) (string-bytes source)
        (length decoded) (string-to-list (substring decoded 16367))))
```

- Pinned GNU: `a360712c9d272d950d8d8255ef74570f7e90b7d9`, release 31.1.
  The checked `linux-gtk3` oracle printed `(t 16369 16370 16368 (13))` on
  this build. That observed drop of FF is not a portable behavior contract.
- Source path: [`decode_coding_emacs_mule`, `src/coding.c:2343–2347`](https://github.com/emacs-mirror/emacs/blob/a360712c9d272d950d8d8255ef74570f7e90b7d9/src/coding.c#L2343)
  rewinds `src_base` by one physical byte at a full charbuf when a positive
  DOS lookahead is pending. For expanded byte8 FF this lands on `BF`, not
  the original `C1` character head. The next invocation's
  [`ONE_MORE_BYTE`, `src/coding.c:633–657`](https://github.com/emacs-mirror/emacs/blob/a360712c9d272d950d8d8255ef74570f7e90b7d9/src/coding.c#L633)
  calls `string_char_advance` on that continuation.
  [`string_char_and_length`, `src/character.h:372–380`](https://github.com/emacs-mirror/emacs/blob/a360712c9d272d950d8d8255ef74570f7e90b7d9/src/character.h#L372)
  requires a non-ASCII head of at least `C0` through `eassume`; `BF` violates
  that requirement. `src/lisp.h:176–184` makes this a compiler assumption
  even when runtime checking is disabled.
- Actual GDB trace on the checked binary: the first call handed production
  `consumed=16369`, `consumed_char=16369`, `charbuf_used=16368` against
  `src_bytes=16370`. The second decoder call started at that consumed offset,
  then handed production `consumed=32749`, `consumed_char=32737`,
  `charbuf_used=16368`, `result=3` (`CODING_RESULT_INVALID_SRC`). The declared
  physical source extent was still 16370. The successful process exit and
  dropped FF therefore conceal traversal beyond that extent; they do not
  establish a safe discard rule. No out-of-source memory bytes were dumped.
- **Verified Neo policy:** keep the
  Rust cursor bounded and character-aligned. At a DOS lookahead/refill
  boundary, rewind to the saved original character start and reprocess the
  whole byte8 character. Neomacs ran the form above and printed
  `(t 16369 16370 16369 (13 4194303))`, exit 0.
  This is a deliberate safe alternative to undefined GNU behavior, not a
  parity assertion. External one-byte lookahead still rewinds one byte, preserving
  defined GNU behavior. Defined negative-literal lookahead and short-input
  reparse behavior remain separate normative matrix cases.
- The GNU oracle check, debugger command and bounded short controls
  returned 0. The GNU executable used for this trace had SHA256:
  `fc4353a11899f1185cb63c56bfb27a0633f9a415b32bcbf1e03a5f59c5c8aeb0`.

## Controlling-TTY 2nd-`C-g` emergency escape timing and regex restart (`src/keyboard.c:12615-12711`)

- GNU Emacs `handle_interrupt` (`src/keyboard.c:12615-12711`) can run from an async
  POSIX `SIGINT` signal handler in CBREAK mode (`handle_interrupt(true)`) or from
  `maybe_quit()` -> `process_pending_signals()` -> `handle_async_input()` ->
  `kbd_buffer_store_event()` -> `handle_interrupt(false)` under Linux `SIGIO`
  (including inside `re_match_2_internal` at `src/regex-emacs.c:4901,5236`), and
  when the user continues from `SIGTSTP` + `Auto-save?` + `Abort?` the matcher
  **resumes in place** at its saved C stack state.
- Neomacs never invokes Lisp (`Fdo_auto_save` / orderly abort) from an async
  signal handler or from the background input-bridge thread while the evaluator
  thread holds `&mut Context`. Instead, Neomacs triggers controlling-TTY 2nd-`C-g`
  emergency escape synchronously at evaluator safe points (`maybe_quit_slow`) AND
  inside retryable pure-Rust regex/search matcher leaves (`search.rs` passing a
  leaf-scoped `RegexQuitControl::retryable_tty_escape()` down to the matcher
  polling sites, covering both terminating and runaway regexes under
  `inhibit-quit = t` without wrapping `prepare_buffer_regexp_search` or
  non-retryable leaves such as CCL/font/treesit).
- Observable restart-from-scratch divergence when continuing after a mid-regex
  2nd-`C-g` emergency escape: unlike GNU's in-place resume, Neomacs unwinds the
  matcher, restores the saved buffer point as a byte position, runs
  `eval.maybe_quit()?` (`SIGTSTP` + `Auto-save?` + `Abort?`), and restarts the
  search builtin from the top. As a result, a continued mid-regex escape:
  1. re-runs `prepare_buffer_regexp_search` / `syntax-propertize` hooks;
  2. loses completed iterations when `COUNT > 1` (the restarted builtin re-runs
     the full `COUNT` from the saved starting point);
  3. observes any mutations performed by `auto-save-hook` (such as changes to
     `case-fold-search`, `search-spaces-regexp`, the syntax table, buffer text,
     or switching/killing the current buffer before the restart, in which case
     restoring point on the original buffer id is a no-op if killed and the
     restarted search runs in whichever buffer `auto-save-hook` left current);
     and
  4. restores the starting point as a raw byte position, which can differ from
     its original logical position if `auto-save-hook` edited text before point.
- Remaining boundary: arbitrary non-polling native Rust loops that never reach
  `maybe_quit()` or `poll_quit_for_leaf()` cannot be escaped via 2nd `C-g` until
  they return to an evaluator safe point (same architectural boundary as 1st
  `C-g`).
