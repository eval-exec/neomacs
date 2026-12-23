# Startup focus: keyboard dead after an immediate EXWM start

## Symptom

`startx ... neomacs -f exwm-wm-mode` left the frame with no X input focus:
`xdotool getwindowfocus` printed nothing and every keystroke was dropped.  The
same EXWM start performed 0.5 s later (the `exwm-session.el` harness) worked.

## Root cause

Not EXWM, not the input-drain fix (`kxkzuuur`), and not the redisplay driver.

Neomacs never moved X input focus to a frame on its own.  GNU Emacs calls
`x_focus_frame` (`XSetInputFocus`) while creating/selecting a frame, so a frame
is keyboard-focused before user code runs.  Neomacs's display runtime has no
equivalent: it only *observes* focus (`WindowEvent::Focused`,
`crates/neomacs-display-runtime/src/render_thread/window_events.rs`) and moves X
focus only when Lisp calls `x-focus-frame`
(`crates/neovm-display/src/emacs_core/display/display/mod.rs` →
`x11_compat::focus_window`).

So with a bare X server and EXWM started during command-line processing, no one
focused the frame.  Starting EXWM later worked only because EXWM itself focuses
the frame once it is running.

Measured, not assumed: at the epoch of `-l`/`-f` the initial frame already
exists with its X window id published (`selected-window-id="2097156"`), so the
gap is **focus**, not frame realization or startup ordering.

## Fix

GNU Emacs 31.1 does **not** call `x_focus_frame` during initial frame creation
(`src/xterm.c` leaves a newly mapped frame unfocused on a WM-less X server
until a window manager or Lisp calls `x-focus-frame`, as verified by
`cursor_focus_gui_oracle`).  Instead, EXWM's own `exwm--init` calls
`(select-frame-set-input-focus frame)` and `(exwm-workspace-switch 0 t)` →
`(x-focus-frame frame)`, which moves X input focus via
`x11_compat::focus_window` (`XSetInputFocus`) once `builtin_x_focus_frame`
forwards X11 focus requests to the native window id.

An earlier workaround in `lisp/term/neo-win.el`
(`neomacs--focus-initial-gui-frame-setup`) focused the initial GUI frame
unconditionally from `window-setup-hook`, which diverged from GNU Emacs 31.1
and broke unfocused-frame cursor parity (`cursor_focus_gui_oracle`).  With
`builtin_x_focus_frame` issuing `XSetInputFocus`, EXWM startup focus works
without any startup focus hook, matching GNU Emacs 31.1.

The test provisions the pinned XELB/EXWM packages from the MELPA source lock and
needs the X11 tools (`Xvfb`/`Xephyr`, `xauth`, `xdpyinfo`, `xprop`, `xdotool`,
`xterm`) on `PATH` (they are part of `nix develop`; see
[`milestone-0-architecture.md`](./milestone-0-architecture.md)).  Build the
harness binary with `cargo xtask fresh-build --profile release-fast`, then run
both tests with `NEOMACS_REQUIRE_EXWM=1` so missing prerequisites fail instead of
skipping:

```
NEOMACS_REQUIRE_EXWM=1 cargo test -p neomacs-gui-tests --test gui -- exwm_immediate_start_receives_keyboard_input
NEOMACS_REQUIRE_EXWM=1 cargo test -p neomacs-gui-tests --test gui -- exwm_delayed_start_receives_keyboard_input
```

Expected results:

```
PASS
PASS
```

Client probe regression: `exwm_manages_external_client_lifecycle`.

## Follow-up: NOACTIVATE and the EXWM focus loop

`x-focus-frame` with NOACTIVATE (second argument non-nil) must only set X input
focus.  Neomacs's display-host `FrameHostRequest::Focus` activates the window by
sending `_NET_ACTIVE_WINDOW`, which EXWM answers for a workspace frame by
calling `(x-focus-frame frame t)` again — an infinite focus/cursor flicker
loop.  `builtin_x_focus_frame` now skips the host activation request on X11 when
NOACTIVATE is non-nil (the direct X11 `SetInputFocus` still runs); a plain call
still sends one host activation.  Regression test:
`x_focus_frame_no_activate_skips_x11_host_activation`.

## Gotcha

A stale byte-compiled `lisp/term/neo-win.elc` shadows the `.el` source: editing
the `.el` alone does not take effect until it is rebuilt
(`cargo xtask fresh-build --profile release-fast`) or byte-compiled
(`neomacs -Q --batch -f batch-byte-compile lisp/term/neo-win.el`).  This cost one
false "still FAIL" run while debugging.

## See also

The separate `initial-window-system` gate that stops EXWM from starting at all
with `-f exwm-wm-mode` is covered in `startup-init-notes.md`.
