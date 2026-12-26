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
- Probe forms: `docs/audit/gnu-c-calls-into-lisp-probes/`, one file each.
  The id in brackets after each entry below names its file.
- Runner: `scripts/audit/run-lisp-call-probes.sh GNU NEOMACS DIR`.  It runs
  each probe under `-Q --batch` with lexical-binding and stdin from
  `/dev/null`.
- Transcript: `docs/audit/gnu-c-calls-into-lisp-transcript.md`.  It holds
  the oracle check's profile and feature lines and both printed results for
  every probe.
- Binaries: the oracle (`oracle profile: linux-gtk3`, with a feature line
  that includes SQLITE3) and a release build of b31a6c0afa (main after
  #1475).

Probes a19 and b05 printed the same result on both binaries, so they
establish nothing.  A divergence listed under "Source-only" has only been
read from the source, because its probe needs a GUI, a TTY, several frames
or the network.  Its GNU result is UNATTESTED.

## Confirmed divergences, by fix batch

### 1. Bytecode decoding

- **interactive-p, bytecode.c:1485** (MISSING). [a01, a01b]  Neomacs decodes opcode
  0164 as `%%obsolete-forward-char` and 0141 as `%%obsolete-mark`.
  - Probe: `(fset 'interactive-p (lambda () 'cell))`, then
    `(funcall (make-byte-code '() "\164\207" [] 1))`.
    GNU: `cell`.  Neomacs:
    `(invalid-function #<subr %%obsolete-forward-char>)`.
  - Opcode 0141 errors with `#<subr %%obsolete-mark>` where GNU runs
    save-current-buffer.
  - Adjacent, not by-name.  GNU signals "Invalid byte opcode: op=N, ptr=P"
    only when an invalid opcode executes, but Neomacs fails the whole
    decode.  Neomacs also rejects the obsolete opcodes 0215 (`catch`),
    0217 (`condition-case`) and 0220/0221 (`temp-output-buffer-*`), which
    GNU still runs.

### 2. Reader

- **read-minibuffer, lread.c:2481, 2508** (INLINE). [a13, a20]  `(read t)` and
  `(read-positioning-symbols t)` read stdin through a Rust path.  GNU calls
  `read-minibuffer` with the prompt "Lisp expression: ".
  - With the cell rebound, GNU: `(cell (("Lisp expression: ")))`.
    Neomacs: end-of-file from stdin.
- **char-from-name, lread.c:2587** (INLINE). [a14]  `\N{NAME}` uses Rust Unicode
  tables, not the cell.
  - With the cell rebound to return ?Z, `(read "?\\N{NOT A REAL NAME}")`.
    GNU: `90`.  Neomacs: invalid-read-syntax.

### 3. Minibuffer

- **record-window-buffer, minibuf.c:692** (INLINE). [b10]  read_minibuf records
  the minibuffer window's previous buffer.
  - Calls in one `read-from-minibuffer`: GNU 1, Neomacs 0.
- **activate-input-method, minibuf.c:899** (MISSING). [b11]  INHERIT-INPUT-METHOD
  is ignored.
  - GNU: `("probe-im")`.  Neomacs: `nil`.
- **add-to-history, minibuf.c:974** (CONDITION). [b13]  GNU calls it even for
  HIST=t, and passes the same string object it returns.  Neomacs also falls
  back silently when the function is unbound.
  - GNU: `((probe-h t) t)`.  Neomacs: `((probe-h minibuffer-history) nil)`.
- **minibuffer-inactive-mode, minibuf.c:1019** (MISSING). [b14]  GNU puts
  ` *Minibuf-0*` in this mode at startup and on each read.
  - Major mode: GNU `minibuffer-inactive-mode`, Neomacs `fundamental-mode`.
- **format-prompt, minibuf.c:1565** (INLINE). [b15]  `read-buffer` builds its
  prompt in Rust.  It also uses HIST nil instead of `buffer-name-history`.
  - GNU: `((("B" "*scratch*")) ("*scratch*"))`.  Neomacs: `(nil nil)`.
- Related, through the same command-loop entry: **help-form-show,
  keyboard.c:3397** (MISSING). [a12]
  - `(read-char)` with `help-form` set and `help-char` unread.
    GNU: `(97 (shown))`.  Neomacs: `(8 nil)`.

### 4. Buffers

- **rename-auto-save-file, buffer.c:1725** (MISSING). [b01]
  - GNU: `(ras)`.  Neomacs: `nil`.
- **uniquify--rename-buffer-advice, buffer.c:1729** (MISSING). [b02]
  - GNU: `(("probe-u" nil))`.  Neomacs: `nil`.
- **get-scratch-buffer-create, buffer.c:1799, 1820** (INLINE). [b03]
  `other-buffer` with no other buffer creates `*scratch*` in Rust.
  - GNU: `(t lisp-interaction-mode)`.  Neomacs: `(nil fundamental-mode)`.
- **messages-buffer-mode, xdisp.c:12347** (MISSING). [b17]  A new log buffer
  gets no mode.
  - GNU: `messages-buffer-mode`.  Neomacs: `fundamental-mode`.
- **replace-buffer-in-windows, window.c:3727** (CONDITION). [c07]  It is skipped
  when `kill-buffer-quit-windows` is non-nil.
  - Calls: GNU 1, Neomacs 0.

### 5. Windows

- **window--pixel-to-total and window--resize-root-window, window.c:3348,
  3356** (INLINE). [c02, c02b, c03]  `delete-other-windows-internal` and frame resizes
  compute sizes in Rust.
  - Calls: GNU 2, Neomacs 0, both for `delete-other-windows-internal` and
    for `set-frame-size`.
- **window-deletable-p and delete-window, window.c:2682-2683** (MISSING). [c04]
  `set-window-configuration` never deletes a window whose dedicated buffer
  was killed.
  - GNU: `(1 1)`.  Neomacs: `(0 2)`.
- **record-window-buffer, window.c:4475, 7768** (INLINE). [c05, c05b]
  - In `set-window-buffer`: GNU 1 call, Neomacs 0.
  - With `window-point-insertion-type` t, the recorded marker's insertion
    type: GNU `t`, Neomacs `nil`.
- **display-buffer, window.c:4489** (MISSING). [c06]  `other-window-for-scrolling`
  ignores `other-window-scroll-buffer`.
  - GNU: `(#<buffer osb> ((t nil)))`.  Neomacs: `(#<buffer *scratch*> nil)`.

### 6. Files

- **copy-directory and delete-directory, fileio.c:2827-2847** (INLINE). [b07]
  `rename-file` across filesystems copies and deletes in Rust.
  - GNU: `(copy del)`.  Neomacs: `nil`.
- **get-buffer-window-list, fileio.c:3986** (MISSING). [b08]
  `insert-file-contents` with REPLACE does not rescale other windows' points.
  - Calls: GNU 1, Neomacs 0.
- **make-lock-file-name, filelock.c:558** (CONDITION). [b09]  Neomacs falls back
  to a Rust `.#` name when the function is unbound.
  - GNU: `void-function`.  Neomacs: `nil`.

### 7. Command loop and editing

- **undo-auto-amalgamate, cmds.c:288; expand-abbrev, cmds.c:424;
  internal-auto-fill, cmds.c:489** (CONDITION). [a02, a02b]
  - `self-insert-command` with N=0: GNU `(amalg post)`, Neomacs `nil`.
  - A non-nil auto-fill result clears `undo-auto--this-command-amalgamating`:
    GNU `nil`, Neomacs `t`.
- **undo-auto--undoable-change, insdel.c:2106** (CONDITION). [a06]  Neomacs has
  an fboundp guard.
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

- **oclosure-interactive-form, data.c:1213** (CONDITION). [a03]  Its errors are
  swallowed.
  - GNU: `(err (error "boom"))`.  Neomacs: `nil`.
- **function-documentation and substitute-command-keys, doc.c:359, 379,
  452** (CONDITION). [a04, a04b]  GNU calls `substitute-command-keys` for a nil doc
  too, and signals void-function when the callee is unbound.
  - nil doc: GNU `((called nil))`, Neomacs `nil`.
  - Unbound `function-documentation`: GNU
    `(void-function function-documentation)`, Neomacs returns the docstring.
- **display-warning, eval.c:698** (MISSING). [a05]  `defvaralias` over a bound
  variable does not warn.
  - GNU: `(((defvaralias losing-value dw-a) "Overwriting value of ‘dw-a’ by aliasing to ‘dw-b’"))`.
    Neomacs: `nil`.
- **map-keymap-sorted, keymap.c:641** (MISSING). [a15]  The SORT-FIRST argument
  is ignored.
  - GNU: `(sorted)`.  Neomacs: `nil`.
- **help--describe-map-tree, keymap.c:2939-2995** (CONDITION). [a18]  When
  `overriding-terminal-local-map` is set, Neomacs omits the major-mode,
  minor-mode and keymap-property sections.
  - Sections described, and whether one is "Major Mode Bindings":
    GNU `(6 t)`, Neomacs `(5 nil)`.
- **internal--syntax-propertize, syntax.c:487** (CONDITION). [a22]  Scanners
  other than `parse-partial-sexp` do not mute its errors the way
  `safe_calln` does.
  - GNU: `(error "internal--syntax-propertize did not move syntax-propertize--done")`.
    Neomacs: `(error "boom")`.
- **syntax-ppss, syntax.c:603** (INLINE). [a23]  Backward comment lossage
  reparses in Rust.
  - Calls: GNU 1, Neomacs 0.

## Source-only divergences (need a GUI, a TTY or the network)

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
- **Frames, continued.**
  - `get-mru-frame` in `delete-frame` (frame.c:2754) is INLINE: Neomacs
    picks the most recently used frame in Rust.  `make-frame` fails in
    batch on both binaries, so this needs a multi-frame session.
- **Buffers.**
  - `kill-buffer--possibly-save` (buffer.c:1957) is MISSING.  It only runs
    interactively.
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
| callint.c (since #1475) | `read-file-name`, `handle-shift-selection`, `add-to-history`, `read-number`, `use-region-p`, `read-minibuffer`, `eval-minibuffer` |
| Editing | `undo-auto-amalgamate` and `kill-forward-chars` (cmds.c:236, 258) |
| Prompts | `y-or-n-p` (fns.c:3649, fileio.c:2216) |
| Command loop | `undefined` and `command-execute` (keyboard.c:1514, 1545); `timer-event-handler` (keyboard.c:4874) |
| Keymaps | `key-valid-p` and `key-parse` (keymap.c:1065, 1067); `help--describe-map-tree` for the other sections |
| Menus | `substitute-command-keys` in menus (keyboard.c:9100), errors (print.c:1112) and syntax descriptions (syntax.c:1448) |
| Files | `substitute-env-in-file-name`, `after-insert-file-set-coding`, `format-decode`, `format-annotate-function`, `make-directory` |
| File locks | `userlock--ask-user-about-supersession-threat`, `ask-user-about-lock`, `userlock--handle-unlock-error` |
| Minibuffer | `minibuffer-quit-recursive-edit`, `minibuffer-mode`, `minibuffer-inactive-mode` at exit |
| Frames | `make-initial-minibuffer-frame` |
| Shutdown | `run-hook-query-error-with-timeout` (emacs.c:3020) |
| Auto-save | `display-warning` for auto-save errors (fileio.c:6243) |
| Selection | `gui-set-selection` for `select-active-regions` (keyboard.c:1638) |
| Windows | `window--resize-root-window` in `set-window-configuration`; `window--resize-root-window-vertically` |
| TTY faces | `tty-color-desc`, `tty-color-alist` |

## Not applicable

| Reason | Sites |
|---|---|
| Other window systems (Android, Haiku, NS, PGTK) | Their copies of the tooltip family |
| GTK | `gtkutil.c`; `frame-monitor-workarea` in xmenu.c |
| X session management and keyboard | `xsmfns.c`; `vendor-specific-keysyms` in xterm.c |
| Text conversion | `textconv.c` (`deactivate-mark`, `push-mark`) |
| Native compilation | `comp-subr-trampoline-install` (data.c:925) |
| Malloc warnings | `display-warning` (alloc.c:582): needs SIGDANGER or a non-system malloc |
| Windows build tree | `file-truename` (emacs.c:567) |
| NS geometry | `ns-parse-geometry` (frame.c:6658) |
