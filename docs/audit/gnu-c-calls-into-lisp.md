# GNU C calls into Lisp, and what Neomacs does at each site

Neomacs loads GNU's Lisp unchanged, so the boundary between Rust and Lisp
should be GNU's boundary between C and Lisp.  Wherever GNU's C calls a Lisp
function by name (`calln (Qfoo, ...)`, `call1 (Qfoo, ...)`,
`safe_calln (Qfoo, ...)`, `CALLN (Ffuncall, Qfoo, ...)`), the Rust port must
call that symbol's current function cell, at the same point and under the
same condition.  Three things go wrong when the port re-implements the Lisp
in Rust or skips the call:

- rebinding or advising the function has no effect;
- the Lisp's own side effects are lost (hooks, history variables, major
  modes, window state);
- the Lisp's errors are not signalled, or are signalled differently.

GNU source: emacs-31.1, a360712c9d272d950d8d8255ef74570f7e90b7d9.

## Census

`scripts/audit/gnu-c-calls-into-lisp.py <gnu-source> out.json` finds 179 call
sites in `src/*.c` and `src/*.m` whose callee is defined in `lisp/` rather
than by a C `DEFUN`.  They go to 103 distinct functions.  The scanner matches
whole files, so calls wrapped across lines are found, and it reads the
function slot of each call form (`--self-test` checks both).  Calls through a
variable (`Vfoo`), the `run_hook*` family and `Fapply` of a computed symbol
are out of scope.

Each site was read in GNU and matched to its Neomacs port, then classified:

- **CELL**: calls the function cell at the corresponding point, under the
  same condition.
- **INLINE**: re-implements the callee in Rust, or calls a Rust helper.
- **MISSING**: the enclosing function is ported, but the call is skipped.
- **CONDITION**: calls the cell, but under a different condition, or
  swallows its errors.
- **UNPORTED**: the enclosing C function has no port.
- **NA**: a platform or feature Neomacs does not have.

A divergence is **confirmed** when its probe printed different results on
the attested oracle and on Neomacs.
- Probe forms: `docs/audit/gnu-c-calls-into-lisp-probes.el`, each under a
  `;;; probe: ID` line.  The id in brackets after each entry below is the
  probe's short id, the part of its full id before the first `-` (`c10`
  for `c10-op220-221-tob`).  The runner accepts either form.
- Runner: `scripts/audit/run-lisp-call-probes.sh GNU NEOMACS PROBES.el [ID...]`.
  It runs each probe under `-Q --batch` with lexical-binding, stdin from
  `/dev/null` and a 30 second kill timeout.  The verdict compares each
  run's stdout, then a `stderr:` marker and its stderr, then its exit
  status, so a line on one stream never matches the other.  It drops
  only empty lines, the
  indented backtrace frames after an `Error: ` line, and the
  `debug-early-backtrace...done` line.  An unknown ID is an error.
- Transcript: the appendix at the end.  It holds the oracle check's profile
  and feature lines and both printed results for every probe.
- Binaries: the oracle (`oracle profile: linux-gtk3`, with a feature line
  that includes SQLITE3) and a release build of b31a6c0afa (main after
  #1475).

Probes a19 and b05 printed the same result on both binaries, so they
establish nothing.  A divergence listed under "Source-only" has only been
read from the source, because its probe needs a GUI, a TTY, several frames
or the network.  Its GNU result is UNATTESTED.

## Confirmed divergences, by fix batch

### 1. Bytecode decoding

- Fixed: **interactive-p, bytecode.c:1485**. [a01, a01b]  The appendix
  records the build before the fix, which decoded opcode 0164 as
  `%%obsolete-forward-char` and 0141 as `%%obsolete-mark`.
  - Probe: `(fset 'interactive-p (lambda () 'cell))`, then
    `(funcall (make-byte-code '() "\164\207" [] 1))`.
    GNU: `cell`.  That build:
    `(invalid-function #<subr %%obsolete-forward-char>)`.
  - Opcode 0141 errored with `#<subr %%obsolete-mark>` where GNU runs
    save-current-buffer.
  - Now 0164 calls the `interactive-p` cell and 0141 runs
    save-current-buffer, in the interpreter and under the JIT.  The oracle
    tests are in `crates/neovm-oracle-tests/src/bytecode_buffer_opcodes.rs`.
- Fixed: **invalid and obsolete opcodes**. [c08, c09]  The appendix
  records the build before the fix.  GNU signals "Invalid byte opcode:
  op=N, ptr=P" only when an invalid opcode executes, but that build failed
  the whole decode.  It also rejected the obsolete opcodes 0215 (`catch`)
  and 0217 (`condition-case`), with "obsolete GNU opcode".  GNU still runs
  them (bytecode.c:960, 1022).
  - 0215 with tag `tag` and body `(throw 'tag 5)`: GNU `5`.
  - 0217 with body `(error "x")` and handlers `((error 'caught))`: GNU
    `caught`.
  - Now every byte without an opcode, byte 0 included, decodes and
    signals GNU's error when it runs, and 0215 and 0217 run the evaluator's
    `catch` and `condition-case`.  The oracle tests are in
    `crates/neovm-oracle-tests/src/bytecode_obsolete_opcodes.rs`.
- Fixed: **display-buffer, window.c:4489, through opcode 0221**.
  [c10, c10b]  GNU's 0221 calls `temp_output_buffer_show`, which calls
  `display-buffer`.  That build rejected 0220 and 0221 at decode.
  - c10 runs 0220 then 0221 on `"*tob*"`, recording `display-buffer`
    calls.  GNU: `(42 ("*tob*" "*tob*") t)`.  That build stopped at 0220
    (byte offset 1).
  - c10b binds `standard-output` with `varbind` and runs 0221 alone.
    GNU: `(42 ("*tob2*" "*tob2*") t)`.  That build rejected 0221 (byte
    offset 4).
  - Now 0220 and 0221 run ports of `temp_output_buffer_setup` (print.c:591)
    and `temp_output_buffer_show` (window.c:4537), which call
    `display-buffer` through its function cell.

### 2. Reader

- Fixed: **read-minibuffer, lread.c:2481, 2508**. [a13, a20]  The
  appendix records the build before the fix, where `(read t)` and
  `(read-positioning-symbols t)` read stdin through a Rust path.  GNU calls
  `read-minibuffer` with the prompt "Lisp expression: ".
  - With the cell rebound, GNU: `(cell (("Lisp expression: ")))`.
    That build: end-of-file from stdin.
  - Now both call the `read-minibuffer` cell for a `t` or `read-char`
    stream.
- Fixed: **char-from-name, lread.c:2587**. [a14]  That build resolved
  `\N{NAME}` with Rust Unicode tables, not the cell.
  - With the cell rebound to return ?Z, `(read "?\\N{NOT A REAL NAME}")`.
    GNU: `90`.  That build: invalid-read-syntax.
  - Now every reader with an evaluator calls the cell mid-form, through
    the same parse-boundary call as a `#s(hash-table ...)` literal with a
    user test, so the call sees a buffer or marker stream at the parse
    position.  Readers with no evaluator keep the tables: the bootstrap
    scans of our own Lisp tree, and the parse of a file's
    `read-symbol-shorthands:` value, which GNU leaves to the Lisp in
    `hack-read-symbol-shorthands-function` (a call through a variable,
    outside this census).
  - The oracle tests for both entries are in
    `crates/neovm-oracle-tests/src/read/reader_calls_into_lisp.rs`.

### 3. Minibuffer

- Fixed: **record-window-buffer, minibuf.c:692**. [b10]  read_minibuf
  records the minibuffer window's previous buffer.
  - Calls in one `read-from-minibuffer`: GNU 1, that build 0.
  - Now read_minibuf calls the cell on the minibuffer window before it
    activates that window.
- Fixed: **activate-input-method, minibuf.c:899**. [b11]  That build
  ignored INHERIT-INPUT-METHOD.
  - GNU: `("probe-im")`.  That build: `nil`.
  - Now the caller's `current-input-method` is taken before the minibuffer
    buffer is current, and passed to the cell when it is a string and the
    function is bound.
- Fixed: **add-to-history, minibuf.c:974**. [b13]  That build skipped the
  call for HIST=t, passed a copy of the string, and fell back silently when
  the function was unbound.
  - GNU: `((probe-h t) t)`.  That build: `((probe-h minibuffer-history)
    nil)`.
  - Now the cell is called with HISTVAR as given and the string the read
    returns, with no `fboundp` check.
- Fixed: **minibuffer-inactive-mode, minibuf.c:1019**. [b14, b14b]
  set_minibuffer_mode puts ` *Minibuf-0*` in this mode at startup, and
  read_minibuf calls it again (minibuf.c:823) before each read.  The exit
  call (minibuf.c:1220) was already ported.
  - Startup major mode of ` *Minibuf-0*`: GNU `minibuffer-inactive-mode`,
    that build `fundamental-mode`.
  - `(minibuffer-depth)` and buffer at each call during one
    `read-from-minibuffer`: GNU `((1 " *Minibuf-0*") (0 " *Minibuf-1*"))`,
    that build `((0 " *Minibuf-1*"))`.
  - Now startup runs `set_initial_minibuffer_mode` before the first
    `recursive-edit`, and read_minibuf resets ` *Minibuf-0*` once the new
    depth is entered.
- Fixed: **format-prompt, minibuf.c:1565**. [b15]  That build built the
  `read-buffer` prompt in Rust, used the head of a list default as the
  default, and used HIST nil instead of `buffer-name-history`.
  - GNU: `((("B" "*scratch*")) ("*scratch*"))`.  That build: `(nil nil)`.
  - Now `read-buffer` calls the `format-prompt` cell with the prompt minus
    its colon and the default (the car of a list), and completes with
    `buffer-name-history` and the whole default.
- Fixed, through the same command-loop entry: **help-form-show,
  keyboard.c:3397**. [a12]
  - `(read-char)` with `help-form` set and `help-char` unread.
    GNU: `(97 (shown))`.  That build: `(8 nil)`.
  - Now `read_char`'s help step runs for `read-char`, `read-event`,
    `read-char-exclusive` and `read-key-sequence`.  It saves the window
    configuration, calls the cell, reads the next event, and restores the
    configuration unless a mouse click came while the help was up.
- The oracle tests are in
  `crates/neovm-oracle-tests/src/minibuffer_calls_into_lisp.rs` and
  `crates/neovm-oracle-tests/src/read_char_help_form.rs`.

### 4. Buffers

- Fixed: **rename-auto-save-file, buffer.c:1725**. [b01]
  - GNU: `(ras)`.  That build: `nil`.
  - Now `rename-buffer` calls the cell when the buffer visits no file and
    has an auto-save name, before `buffer-list-update-hook`.
- Fixed: **uniquify--rename-buffer-advice, buffer.c:1729**. [b02]
  - GNU: `(("probe-u" nil))`.  That build: `nil`.
  - Now `rename-buffer` always calls the cell, with the requested name and
    UNIQUE, after `buffer-list-update-hook`.
- Fixed: **get-scratch-buffer-create, buffer.c:1799, 1820** (INLINE). [b03]
  That build's `other-buffer` with no other buffer created `*scratch*` in
  Rust.
  - GNU: `(t lisp-interaction-mode)`.  That build: `(nil fundamental-mode)`.
  - Now `other-buffer` returns the cell's value under `safe_calln` (nil on
    error).  `other_buffer_safely` in `kill-buffer` calls it the same way
    and falls back to `get-buffer-create` plus `set-buffer-major-mode`.
    Frame creation's own `*scratch*` fallback (frame.c `make_frame`) is
    still Rust.
- Fixed: **messages-buffer-mode, xdisp.c:12347**. [b17]  A new log buffer
  got no mode.
  - GNU: `messages-buffer-mode`.  That build: `fundamental-mode`.
  - Now `message_dolog` calls the cell, when bound, on a log buffer it just
    created, with that buffer current.  A signal from it propagates out of
    `message`, the echo-area printer and the log line of a muted
    `safe_funcall` or `dsafe_call` error.  Other internal diagnostics
    (`add_to_log`) drop it.
- Fixed: **replace-buffer-in-windows, window.c:3727** (CONDITION). [c07]
  That build skipped it when `kill-buffer-quit-windows` was non-nil.
  - Calls: GNU 1, that build 0.
  - Now `kill-buffer` calls the cell whenever it is bound.  window.el
    handles `kill-buffer-quit-windows` itself.

### 5. Windows

- **window--pixel-to-total and window--resize-root-window, window.c:3348,
  3356** (INLINE). [c02, c02b, c03]  `delete-other-windows-internal` and frame
  resizes compute sizes in Rust.
  - Calls: GNU 2, Neomacs 0, both for `delete-other-windows-internal` and
    for `set-frame-size`.
- **window-deletable-p and delete-window, window.c:2682-2683** (MISSING).
  [c04] `set-window-configuration` never deletes a window whose dedicated
  buffer was killed.
  - GNU: `(1 1)`.  Neomacs: `(0 2)`.
- **record-window-buffer, window.c:4475, 7768** (INLINE). [c05, c05b]
  - In `set-window-buffer`: GNU 1 call, Neomacs 0.
  - With `window-point-insertion-type` t, the recorded marker's insertion
    type: GNU `t`, Neomacs `nil`.
- **display-buffer, window.c:4489** (MISSING). [c06]
  `other-window-for-scrolling` ignores `other-window-scroll-buffer`.
  - GNU: `(#<buffer osb> ((t nil)))`.  Neomacs: `(#<buffer *scratch*> nil)`.

### 6. Files

- **copy-directory, delete-directory and delete-file, fileio.c:2827-2847**
  (INLINE). [b07, b07b]  `rename-file` across filesystems copies and
  deletes in Rust.  Both probes check that source and target are on
  different devices and print `inconclusive-same-filesystem` otherwise.
  - A directory (b07), with `copy-directory` and `delete-directory`
    advised.  GNU: `(copy del)`.  Neomacs: `nil`.
  - A regular file (b07b), with `delete-file` advised; it prints the calls
    and whether the target and source exist.  GNU: `((del) t nil)`.
    Neomacs: `(nil t nil)`.
- **get-buffer-window-list, fileio.c:3986** (MISSING). [b08]
  `insert-file-contents` with REPLACE does not rescale other windows' points.
  - Calls: GNU 1, Neomacs 0.
- **display-warning, fileio.c:6243** (CONDITION). [b18]  `auto_save_error`
  returns quietly when `display-warning` is unbound; GNU calls it anyway.
  - Unwritable auto-save name, `display-warning` unbound, `(do-auto-save t)`.
    GNU: `((void-function display-warning) nil)`.  Neomacs: `(done t)`.
- **make-lock-file-name, filelock.c:558** (CONDITION). [b09]  Neomacs falls
  back to a Rust `.#` name when the function is unbound.
  - GNU: `void-function`.  Neomacs: `nil`.

### 7. Command loop and editing

- **undo-auto-amalgamate, cmds.c:288; expand-abbrev, cmds.c:424;
  internal-auto-fill, cmds.c:489** (CONDITION). [a02, a02b]
  - `self-insert-command` with N=0: GNU `(amalg post)`, Neomacs `nil`.
  - A non-nil auto-fill result clears `undo-auto--this-command-amalgamating`:
    GNU `nil`, Neomacs `t`.
- **undo-auto--undoable-change, insdel.c:2106** (CONDITION). [a06]  Neomacs
  has an fboundp guard.
  - `insert` in a buffer with undo enabled: GNU
    `(void-function undo-auto--undoable-change)`, Neomacs `ok`.
- **undo-auto--add-boundary, keyboard.c:1532** (CONDITION). [a09, a09b]
  - Its errors are swallowed.  GNU: the command loop reports "boom".
    Neomacs: `survived "a"`.
  - It is called when `this-command` is nil.  GNU: `(undefined)`.
    Neomacs: `(boundary undefined)`.
- **deactivate-mark, keyboard.c:1611** (CONDITION). [a10]  Its errors are
  swallowed.
  - GNU: "boom".  Neomacs: `survived`.

### 8. Eval, documentation, keymaps, syntax

- **oclosure-interactive-form, data.c:1213** (CONDITION). [a03]  Its errors
  are swallowed.
  - GNU: `(err (error "boom"))`.  Neomacs: `nil`.
- **function-documentation and substitute-command-keys, doc.c:359, 379, 452**
  (CONDITION). [a04, a04b]  GNU calls `substitute-command-keys` for a nil doc
  too, and signals void-function when the callee is unbound.
  - nil doc: GNU `((called nil))`, Neomacs `nil`.
  - Unbound `function-documentation`: GNU
    `(void-function function-documentation)`, Neomacs returns the docstring.
- **display-warning, eval.c:698** (MISSING). [a05]  `defvaralias` over a bound
  variable does not warn.
  - GNU: `(((defvaralias losing-value dw-a) "Overwriting value of ‘dw-a’ by aliasing to ‘dw-b’"))`.
    Neomacs: `nil`.
- **map-keymap-sorted, keymap.c:641** (MISSING). [a15]  The SORT-FIRST
  argument is ignored.
  - GNU: `(sorted)`.  Neomacs: `nil`.
- **help--describe-map-tree, keymap.c:2939-2995** (CONDITION). [a18]  When
  `overriding-terminal-local-map` is set, Neomacs omits the major-mode,
  minor-mode and keymap-property sections.
  - Sections described, and whether one is "Major Mode Bindings":
    GNU `(6 t)`, Neomacs `(5 nil)`.
- **internal--syntax-propertize, syntax.c:487** (CONDITION). [a22]  Scanners
  other than `parse-partial-sexp` do not mute its errors the way `safe_calln`
  does.
  - GNU: `(error "internal--syntax-propertize did not move syntax-propertize--done")`.
    Neomacs: `(error "boom")`.
- **syntax-ppss, syntax.c:603** (INLINE). [a23]  Backward comment lossage
  reparses in Rust.
  - Calls: GNU 1, Neomacs 0.

## Source-only divergences

These need a GUI, a TTY, several frames, an interactive session or the
network, so their probes cannot run in batch.

- **Tooltips.**
  - `run-at-time` (xfns.c:9364, w32fns.c:8091) and `cancel-timer`
    (xfns.c:8909, 9136; w32fns.c:7756, 7849) are INLINE.  The Neomacs host
    keeps a native deadline, so there is no `x-hide-tip` timer in
    `timer-list`.
  - `assq-delete-all` (xfns.c:9175, 9179) and `face-set-after-frame-default`
    (xfns.c:8737) are UNPORTED, because there is no tip frame.
- **Frames.**
  - `window--pixel-to-total` on a font change (frame.c:1074, 1091) is INLINE.
  - `get-mru-window` in do_switch_frame (frame.c:2036) is MISSING.
  - `frame-monitor-attributes` for float frame sizes (frame.c:4962) is
    MISSING.
  - `frame-edges` (frame.c:5007) is INLINE.
  - `face-set-after-frame-default` in reconsider-frame-fonts (frame.c:7101)
    is INLINE.
  - `get-mru-frame` in `delete-frame` (frame.c:2754) is INLINE: Neomacs
    picks the most recently used frame in Rust.  `make-frame` fails in
    batch on both binaries.
- **TTY faces.**
  - `tty-color-standard-values` (xfaces.c:1122) is INLINE.
  - `tty-color-by-index` (xfaces.c:1188) is MISSING.
  - `tty-set-up-initial-frame-faces` on a `tty-color-mode` change
    (term.c:2365) is MISSING.
  - `frame-set-background-mode` (xfaces.c:3904) is CONDITION.
- **Keyboard and echo.**
  - `internal-echo-keystrokes-prefix` (keyboard.c:607, 1588, 2861) is
    MISSING.
  - `help--append-keystrokes-help` (keyboard.c:594) is CONDITION: errors
    fall back to a Rust string.
  - `substitute-command-keys` and `mouse-fixup-help-message` for help-echo
    (keyboard.c:2228, 2282) are CONDITION: they are called when
    `show-help-function` is nil.
  - `command-execute` for `special-event-map` macro bindings
    (keyboard.c:3114) is CONDITION.
  - `internal-timer-start-idle` (keyboard.c:4702) is CONDITION.
  - `window-edges` for mouse-up click and drag (keyboard.c:6693) is MISSING.
  - `keymap-canonicalize` for the menu bar (keymap.c:609) is INLINE.
- **Buffers.**
  - `kill-buffer--possibly-save` (buffer.c:1957) is MISSING.  It only runs
    interactively.
  - `delete-auto-save-file-if-necessary` (buffer.c:1977) is MISSING:
    `kill-buffer` never offers to delete the auto-save file.  Its batch
    probe, b05, printed `nil` on both binaries.
- **Minibuffer.**
  - `record-window-buffer` in zip_minibuffer_stacks (minibuf.c:169-170) is
    UNPORTED.
  - `select-frame-set-input-focus` (minibuf.c:968) is INLINE.
- **Process and D-Bus.**
  - `nsm-verify-connection` on `:tls-parameters` (process.c:3387) is MISSING.
  - `dbus-get-name-owner` for unicast signals (dbusbind.c:1493) is MISSING.
- **Load.**
  - `do-after-load-evaluation` (lread.c:1540): Neomacs logs its Flow
    instead of propagating it.  The probe printed `(error "boom")` on both,
    so the observable path is unclear.

## Sites that call the cell correctly

| Area | Callees (GNU site) |
|---|---|
| Bytecode | `interactive-p` through opcode 0164 (bytecode.c:1485); `display-buffer` through opcode 0221 (window.c:4489) |
| callint.c (since #1475) | `read-file-name`, `handle-shift-selection`, `add-to-history`, `read-number`, `use-region-p`, `read-minibuffer`, `eval-minibuffer` |
| Editing | `undo-auto-amalgamate` and `kill-forward-chars` (cmds.c:236, 258) |
| Prompts | `y-or-n-p` (fns.c:3649, fileio.c:2216) |
| Command loop | `undefined` and `command-execute` (keyboard.c:1514, 1545); `timer-event-handler` (keyboard.c:4874) |
| Keymaps | `key-valid-p` and `key-parse` (keymap.c:1065, 1067); `help--describe-map-tree` for the other sections |
| Menus | `substitute-command-keys` in menus (keyboard.c:9100), errors (print.c:1112) and syntax descriptions (syntax.c:1448) |
| Files | `substitute-env-in-file-name`, `after-insert-file-set-coding`, `format-decode`, `format-annotate-function`, `make-directory` |
| File locks | `userlock--ask-user-about-supersession-threat`, `ask-user-about-lock`, `userlock--handle-unlock-error` |
| Minibuffer | `minibuffer-quit-recursive-edit`, `minibuffer-mode`, `minibuffer-inactive-mode` at exit (minibuf.c:1220) |
| Frames | `make-initial-minibuffer-frame` |
| Shutdown | `run-hook-query-error-with-timeout` (emacs.c:3020) |
| Selection | `gui-set-selection` for `select-active-regions` (keyboard.c:1638) |
| Windows | `window--resize-root-window` in `set-window-configuration`; `window--resize-root-window-vertically` |
| TTY faces | `tty-color-desc`, `tty-color-alist`; `tty-set-up-initial-frame-faces` at startup (dispnew.c:7186) |

## Not applicable

| Reason | Sites |
|---|---|
| Other window systems (Android, Haiku, NS, PGTK) | Their copies of the tooltip family; `file-remote-p` (androidvfs.c); `popup-menu` and `mouse-menu-bar-map` (haikumenu.c); `ns-in-echo-area` (nsterm.m) |
| GTK | `file-name-sans-extension` and `x-gtk-map-stock` (gtkutil.c); `frame-monitor-workarea` (xmenu.c) |
| X session management and keyboard | `emacs-session-save` (xsmfns.c); `vendor-specific-keysyms` (xterm.c) |
| Text conversion | `textconv.c` (`deactivate-mark`, `push-mark`) |
| Native compilation | `comp-subr-trampoline-install` (data.c:925) |
| Malloc warnings | `display-warning` (alloc.c:582): needs SIGDANGER or a non-system malloc |
| Windows build tree | `file-truename` (emacs.c:567) |
| NS geometry | `ns-parse-geometry` (frame.c:6658) |

## Appendix: probe transcript

Output of `scripts/ci/check-gnu-oracle.sh` for the oracle, then
`scripts/audit/run-lisp-call-probes.sh GNU NEOMACS docs/audit/gnu-c-calls-into-lisp-probes.el`
on a Linux host, 2026-12-26.  NEOMACS is the release build of b31a6c0afa.

```
oracle profile: linux-gtk3
oracle features: CAIRO DBUS FREETYPE GIF GLIB GMP GNUTLS GSETTINGS HARFBUZZ JPEG LCMS2 LIBXML2 MODULES NOTIFY INOTIFY PDUMPER PNG RSVG SECCOMP SQLITE3 THREADS TIFF TOOLKIT_SCROLL_BARS TREE_SITTER WEBP X11 XDBE XIM XINERAMA XINPUT2 XPM XRANDR GTK3 ZLIB
GNU Emacs 31.1
DIFF a01b-op141
  GNU: t stderr: exit=0
  NEO: (err (invalid-function #<subr %%obsolete-mark>)) stderr: exit=0
DIFF a01-intp
  GNU: cell stderr: exit=0
  NEO: (err (invalid-function #<subr %%obsolete-forward-char>)) stderr: exit=0
DIFF a02b-autofill
  GNU: nil stderr: exit=0
  NEO: t stderr: exit=0
DIFF a02-si0
  GNU: (amalg post) stderr: exit=0
  NEO: nil stderr: exit=0
DIFF a03-oclo
  GNU: (err (error "boom")) stderr: exit=0
  NEO: nil stderr: exit=0
DIFF a04b-docunb
  GNU: (void-function function-documentation) stderr: exit=0
  NEO: Lisp concepts such as car, cdr, cons cell and list. (fn LIST)" stderr: exit=0
DIFF a04-doc
  GNU: ((called nil)) stderr: exit=0
  NEO: nil stderr: exit=0
DIFF a05-dvalias
  GNU: (((defvaralias losing-value dw-a) "Overwriting value of ‘dw-a’ by aliasing to ‘dw-b’")) stderr: exit=0
  NEO: nil stderr: exit=0
DIFF a06-undoable
  GNU: (void-function undo-auto--undoable-change) stderr: exit=0
  NEO: ok stderr: exit=0
DIFF a09b-nilcmd
  GNU: (undefined) stderr: exit=0
  NEO: (boundary undefined) stderr: exit=0
DIFF a09-boundary
  GNU: Error: error ("boom") stderr: After 0 kbd macro iterations: boom exit=255
  NEO: Error: error ("boom") stderr: survived "a" exit=0
DIFF a10-deact
  GNU: Error: error ("boom") stderr: After 0 kbd macro iterations: boom exit=255
  NEO: Error: error ("boom") stderr: survived exit=0
DIFF a12-helpform
  GNU: (97 (shown)) stderr: exit=0
  NEO: (8 nil) stderr: exit=0
DIFF a13-readt
  GNU: (cell (("Lisp expression: "))) stderr: exit=0
  NEO: Error: end-of-file ("Error reading from stdin") stderr: End of file during parsing: Error reading from stdin exit=255
DIFF a14-charname
  GNU: (90 (("NOT A REAL NAME" t))) stderr: exit=0
  NEO: Error: invalid-read-syntax ("\\N{NOT A REAL NAME}") stderr: Invalid read syntax: "\\N{NOT A REAL NAME}" exit=255
DIFF a15-mapkm
  GNU: (sorted) stderr: exit=0
  NEO: nil stderr: exit=0
DIFF a18-dbb
  GNU: (6 t) stderr: exit=0
  NEO: (5 nil) stderr: exit=0
SAME a19-dale
  GNU: (error "boom") stderr: exit=0
  NEO: (error "boom") stderr: exit=0
DIFF a20-readpos
  GNU: (rebound "Lisp expression: ") stderr: exit=0
  NEO: Error: end-of-file ("Error reading from stdin") stderr: End of file during parsing: Error reading from stdin exit=255
DIFF a22-propz
  GNU: (error "internal--syntax-propertize did not move syntax-propertize--done") stderr: exit=0
  NEO: (error "boom") stderr: exit=0
DIFF a23-ppss
  GNU: 1 stderr: exit=0
  NEO: 0 stderr: exit=0
DIFF b01-ras
  GNU: (ras) stderr: exit=0
  NEO: nil stderr: exit=0
DIFF b02-uniq
  GNU: (("probe-u" nil)) stderr: exit=0
  NEO: nil stderr: exit=0
DIFF b03-scratch
  GNU: (t lisp-interaction-mode) stderr: exit=0
  NEO: (nil fundamental-mode) stderr: exit=0
SAME b05-delas
  GNU: nil stderr: exit=0
  NEO: nil stderr: exit=0
DIFF b07b-rename-file-exdev
  GNU: ((del) t nil) stderr: exit=0
  NEO: (nil t nil) stderr: exit=0
DIFF b07-rename-exdev
  GNU: (copy del) stderr: exit=0
  NEO: nil stderr: exit=0
DIFF b08-gbwl
  GNU: 1 stderr: exit=0
  NEO: 0 stderr: exit=0
DIFF b09-lockname
  GNU: void-function stderr: exit=0
  NEO: nil stderr: exit=0
DIFF b10-rwb
  GNU: 1 stderr: exit=0
  NEO: 0 stderr: exit=0
DIFF b11-aim
  GNU: ("probe-im") stderr: exit=0
  NEO: nil stderr: exit=0
DIFF b13-hist
  GNU: ((probe-h t) t) stderr: exit=0
  NEO: ((probe-h minibuffer-history) nil) stderr: exit=0
DIFF b14b-mb-inactive-read
  GNU: ((1 " *Minibuf-0*") (0 " *Minibuf-1*")) stderr: exit=0
  NEO: ((0 " *Minibuf-1*")) stderr: exit=0
DIFF b14-mb0
  GNU: minibuffer-inactive-mode stderr: exit=0
  NEO: fundamental-mode stderr: exit=0
DIFF b15-fprompt
  GNU: ((("B" "*scratch*")) ("*scratch*")) stderr: exit=0
  NEO: (nil nil) stderr: exit=0
DIFF b17-msgmode
  GNU: messages-buffer-mode stderr: x exit=0
  NEO: fundamental-mode stderr: x exit=0
DIFF b18-autosave-warning
  GNU: ((void-function display-warning) nil) stderr: exit=0
  NEO: (done t) stderr: exit=0
DIFF c02b-dowi-root
  GNU: 2 stderr: exit=0
  NEO: 0 stderr: exit=0
DIFF c02-dowi
  GNU: 2 stderr: exit=0
  NEO: 0 stderr: exit=0
DIFF c03-setsize
  GNU: 2 stderr: exit=0
  NEO: 0 stderr: exit=0
DIFF c04-deletable
  GNU: (1 1) stderr: exit=0
  NEO: (0 2) stderr: exit=0
DIFF c05b-rwb-ins
  GNU: t stderr: exit=0
  NEO: nil stderr: exit=0
DIFF c05-rwb
  GNU: 1 stderr: exit=0
  NEO: 0 stderr: exit=0
DIFF c06-owfs
  GNU: (#<buffer osb> ((t nil))) stderr: exit=0
  NEO: (#<buffer *scratch*> nil) stderr: exit=0
DIFF c07-kbqw
  GNU: 1 stderr: exit=0
  NEO: 0 stderr: exit=0
DIFF c08-op215-catch
  GNU: 5 stderr: exit=0
  NEO: Error: error ("bytecode decode error: obsolete GNU opcode 0x8D at byte offset 2") stderr: bytecode decode error: obsolete GNU opcode 0x8D at byte offset 2 exit=255
DIFF c09-op217-condcase
  GNU: caught stderr: exit=0
  NEO: Error: error ("bytecode decode error: obsolete GNU opcode 0x8F at byte offset 3") stderr: bytecode decode error: obsolete GNU opcode 0x8F at byte offset 3 exit=255
DIFF c10b-op221-tob-show
  GNU: (42 ("*tob2*" "*tob2*") t) stderr: exit=0
  NEO: Error: error ("bytecode decode error: obsolete GNU opcode 0x91 at byte offset 4") stderr: bytecode decode error: obsolete GNU opcode 0x91 at byte offset 4 exit=255
DIFF c10-op220-221-tob
  GNU: (42 ("*tob*" "*tob*") t) stderr: exit=0
  NEO: Error: error ("bytecode decode error: obsolete GNU opcode 0x90 at byte offset 1") stderr: bytecode decode error: obsolete GNU opcode 0x90 at byte offset 1 exit=255
```
