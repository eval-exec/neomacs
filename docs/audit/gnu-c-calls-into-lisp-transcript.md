# Probe transcript

Produced by `scripts/audit/run-lisp-call-probes.sh GNU NEOMACS docs/audit/gnu-c-calls-into-lisp-probes` on a Linux host, 2026-12-26.

- GNU: the attested oracle; `scripts/ci/check-gnu-oracle.sh` printed the first three lines below.
- Neomacs: `cargo xtask fresh-build --release` of b31a6c0afa (main after #1475).
- a06 and a18 were tightened after the first pass (a06 enables undo in its buffer; a18 prints a count and a flag instead of the full title list). They were rerun on the same two binaries, and their lines are those reruns.

```
oracle profile: linux-gtk3
oracle features: CAIRO DBUS FREETYPE GIF GLIB GMP GNUTLS GSETTINGS HARFBUZZ JPEG LCMS2 LIBXML2 MODULES NOTIFY INOTIFY PDUMPER PNG RSVG SECCOMP SQLITE3 THREADS TIFF TOOLKIT_SCROLL_BARS TREE_SITTER WEBP X11 XDBE XIM XINERAMA XINPUT2 XPM XRANDR GTK3 ZLIB
GNU Emacs 31.1
DIFF a01b-op141.el
  GNU: (nil)
  NEO: (err (invalid-function #<subr %%obsolete-mark>))
DIFF a01-intp.el
  GNU: cell
  NEO: (err (invalid-function #<subr %%obsolete-forward-char>))
DIFF a02b-autofill.el
  GNU: nil
  NEO: t
DIFF a02-si0.el
  GNU: (amalg post)
  NEO: nil
DIFF a03-oclo.el
  GNU: (err (error "boom"))
  NEO: nil
DIFF a04b-docunb.el
  GNU: (void-function function-documentation)
  NEO: Error if LIST is not nil and not a cons cell.  See also `car-safe'. Lisp concepts such as car, cdr, cons cell and list. (fn LIST)"
DIFF a04-doc.el
  GNU: ((called nil))
  NEO: nil
DIFF a05-dvalias.el
  GNU: (((defvaralias losing-value dw-a) "Overwriting value of ‘dw-a’ by aliasing to ‘dw-b’"))
  NEO: nil
DIFF a06-undoable.el
  GNU: (void-function undo-auto--undoable-change)
  NEO: ok
DIFF a09b-nilcmd.el
  GNU: (undefined)
  NEO: (boundary undefined)
DIFF a09-boundary.el
  GNU: After 0 kbd macro iterations: boom Error: error ("boom")
  NEO: Error: error ("boom") survived "a"
DIFF a10-deact.el
  GNU: After 0 kbd macro iterations: boom Error: error ("boom")
  NEO: Error: error ("boom") survived
DIFF a12-helpform.el
  GNU: (97 (shown))
  NEO: (8 nil)
DIFF a13-readt.el
  GNU: (cell (("Lisp expression: ")))
  NEO: Lisp expression:  Error: end-of-file ("Error reading from stdin") End of file during parsing: Error reading from stdin
DIFF a14-charname.el
  GNU: (90 (("NOT A REAL NAME" t)))
  NEO: Error: invalid-read-syntax ("\\N{NOT A REAL NAME}") Invalid read syntax: "\\N{NOT A REAL NAME}"
DIFF a15-mapkm.el
  GNU: (sorted)
  NEO: nil
DIFF a18-dbb.el
  GNU: (6 t)
  NEO: (5 nil)
SAME a19-dale.el
  GNU: (error "boom")
  NEO: (error "boom")
DIFF a20-readpos.el
  GNU: (rebound "Lisp expression: ")
  NEO: Lisp expression:  Error: end-of-file ("Error reading from stdin") End of file during parsing: Error reading from stdin
DIFF a22-propz.el
  GNU: (error "internal--syntax-propertize did not move syntax-propertize--done")
  NEO: (error "boom")
DIFF a23-ppss.el
  GNU: 1
  NEO: 0
DIFF b01-ras.el
  GNU: (ras)
  NEO: nil
DIFF b02-uniq.el
  GNU: (("probe-u" nil))
  NEO: nil
DIFF b03-scratch.el
  GNU: (t lisp-interaction-mode)
  NEO: (nil fundamental-mode)
SAME b05-delas.el
  GNU: nil
  NEO: nil
DIFF b07-rename-exdev.el
  GNU: (copy del)
  NEO: nil
DIFF b08-gbwl.el
  GNU: 1
  NEO: 0
DIFF b09-lockname.el
  GNU: void-function
  NEO: nil
DIFF b10-rwb.el
  GNU: 1
  NEO: 0
DIFF b11-aim.el
  GNU: ("probe-im")
  NEO: nil
DIFF b13-hist.el
  GNU: ((probe-h t) t)
  NEO: ((probe-h minibuffer-history) nil)
DIFF b14-mb0.el
  GNU: minibuffer-inactive-mode
  NEO: fundamental-mode
DIFF b15-fprompt.el
  GNU: ((("B" "*scratch*")) ("*scratch*"))
  NEO: (nil nil)
DIFF b17-msgmode.el
  GNU: x messages-buffer-mode
  NEO: x fundamental-mode
DIFF c02b-dowi-root.el
  GNU: 2
  NEO: 0
DIFF c02-dowi.el
  GNU: 2
  NEO: 0
DIFF c03-setsize.el
  GNU: 2
  NEO: 0
DIFF c04-deletable.el
  GNU: (1 1)
  NEO: (0 2)
DIFF c05b-rwb-ins.el
  GNU: t
  NEO: nil
DIFF c05-rwb.el
  GNU: 1
  NEO: 0
DIFF c06-owfs.el
  GNU: (#<buffer osb> ((t nil)))
  NEO: (#<buffer *scratch*> nil)
DIFF c07-kbqw.el
  GNU: 1
  NEO: 0

```
