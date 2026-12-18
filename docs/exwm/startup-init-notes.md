# Startup init: xterm not placed after an immediate EXWM start

## Symptom

With the keyboard fix in place, `startx ... neomacs -f exwm-wm-mode` split the
Emacs window when xterm was launched, but the xterm was never placed in it.  The
same session started 0.5 s later (the `exwm-session.el` harness) placed xterm
correctly.  "Not reparented" is a loose description: EXWM does not reparent
clients at all (`exwm-layout--show` moves each client with `ConfigureWindow` to
cover the Emacs window that shows its buffer).  The real symptom was that EXWM
was **not running**, so nothing ever moved the client.

## Root cause

`exwm-wm-mode` decides how to start from `initial-window-system`
(`docs/exwm/exwm/exwm.el`, `exwm--enable`):

```elisp
(if (eq initial-window-system 'x)
    ;; In case EXWM is to be started from a graphical Emacs instance.
    (add-hook 'window-setup-hook #'exwm--init t)
  ;; In case EXWM is to be started with emacsclient.
  (add-hook 'after-make-frame-functions #'exwm--init t))
```

It then skips its own immediate `exwm--init` while `frame-initial-frame` is
still set:

```elisp
(when-let* ((frame (and (not frame-initial-frame) (exwm--find-x-frame))))
  (exwm--init frame))
```

Neomacs reports `initial-window-system` as `neo` (`main.rs`,
`configure_gnu_startup_state`).  With `-f exwm-wm-mode`, EXWM runs during
command-line processing, while `frame-initial-frame` is still set, so:

1. the immediate `exwm--init` is skipped, and
2. the fallback hook is `after-make-frame-functions`, which never fires for the
   initial frame.

EXWM therefore never starts -- silently, with no error.  Measured without the
fix, at the `-f` epoch:

```
boot: initial-window-system=neo frame-initial-frame=#<frame F1 ...> exwm--root=nil
mid:  exwm--root=nil exwm--connection=nil frame-initial-frame=nil
inspect: exwm--root=nil managed=0 client=nil
```

The delayed start works because by 0.5 s `frame-initial-frame` is nil, so
`exwm-wm-mode` takes the immediate `exwm--init` path regardless of the hook.

## Fix

`crates/neomacs/src/main.rs` publishes the native backend's window-system
symbol in `neomacs--native-window-system` (`x` on X11; `neo` on the other GUI
backends, matching the loaded Lisp layer and GUI admission).  `lisp/term/neo-win.el`, in `window-system-initialization` (native
GUI), marks both `neo` and `x` as window-system-initialized — so `(make-frame
'(... (window-system . x)))` routes to native frame creation instead of trying
to load the absent `term/x-win.el` — and flips `initial-window-system` when the
native backend is X11:

```elisp
(put 'neo 'window-system-initialized t)
(put 'x 'window-system-initialized t)
(when (eq 'x (bound-and-true-p neomacs--native-window-system))
  (setq initial-window-system 'x))
```

`x-create-frame` also stamps X11-backed frames with the GNU `x` window-system
symbol, so `(frame-parameter frame 'window-system)` is `x` as in GNU.  The
window-system dispatch above has already run as `neo`, so the startup feature
check is unchanged; only client code that branches on `initial-window-system`
sees the GNU value.  Measured after the fix:

```
window-system=neo
initial-window-system=x
frame-param-ws=x
terminal-live-p=x
```

## Verification

Prerequisites: the test provisions the pinned XELB/EXWM packages from the
MELPA source lock on its first run, and needs the X11 tools
(`Xvfb`/`Xephyr`, `xauth`, `xdpyinfo`, `xprop`, `xdotool`, `xterm`) on `PATH`
(they are part of `nix develop`; see
[`milestone-0-architecture.md`](./milestone-0-architecture.md)).

`exwm_immediate_start_places_launched_xterm` and
`exwm_delayed_start_places_launched_xterm` in
`crates/neomacs-gui-tests/tests/exwm_support.rs` start a private Xvfb server and, in
`immediate` mode, run the real invocation shape

```
neomacs -Q -l exwm-preload.el -f exwm-wm-mode -l exwm-xterm-probe.el
```

then splits the frame, launches a real xterm, and asserts that the client is both
managed by EXWM and placed on the window that shows its buffer.

```sh
NEOMACS_REQUIRE_EXWM=1 cargo test -p neomacs-gui-tests --test gui -- exwm_immediate_start_places_launched_xterm
NEOMACS_REQUIRE_EXWM=1 cargo test -p neomacs-gui-tests --test gui -- exwm_delayed_start_places_launched_xterm
```

Expected results:

```
PASS
PASS
```

Without the flip the immediate mode fails exactly as reported:

```
diag: exwm--root=nil windows=2
FAIL: xterm managed in split window (immediate start)
```

Related regressions all green: `exwm_immediate_start_receives_keyboard_input` and
`exwm_delayed_start_receives_keyboard_input`, `exwm_manages_external_client_lifecycle`,
`exwm_manages_workspaces_window_types_and_randr`, `cargo test -p neomacs --lib
configure_gnu_startup_state`, and the GUI smoke test
`imageless_gui_startup_runs_early_init_once_on_the_live_gui_terminal`.

## Follow-up: the X arm of `x-backspace-delete-keys-p`

Once frames present as `x`, `normal-erase-is-backspace-setup-frame` calls
`x-backspace-delete-keys-p` during startup.  Neomacs's stub signalled "Window
system frame should be used", aborting startup.  The context-aware
implementation now asks the X server's keyboard map for the BackSpace and
Delete keysyms on live X11 frames (and assumes the standard modern keyboard if
the auxiliary query connection cannot answer).  X11 frames also route
`x-display-monitor-attributes-list` to Neomacs's monitor snapshot and
`x-display-screens` falls back to one screen when the auxiliary query is
unavailable.

## Gotcha

As with the focus fix: a stale byte-compiled `lisp/term/neo-win.elc` shadows the
`.el` and makes a correct edit look inert.  Remove it (or byte-compile) before
testing, and note that the `-l`-only immediate shape does not exercise this gate,
because there `frame-initial-frame` is already nil.  Only `-f exwm-wm-mode`
reproduces the bug.
