# Window & frame management divergences — Neomacs vs GNU Emacs

Oracle parity tests (`divergence_window_frame{,2,3}.rs`) probing window/frame
management under the `--batch` harness.

## Run them

```bash
cargo nextest run -p neovm-oracle-tests -E 'test(/div_wf/)|test(/div_wf2/)|test(/div_wf3/)' --no-fail-fast
```

Authoritative result: **61 tests, 23 pass, 38 divergences.**

## Theme 1 — make-frame is allowed under --batch in Neomacs (36 manifestations)
**Root cause**: Neomacs permits `(make-frame)` under `--batch` (a frame object
is created, `frame-list` grows), whereas GNU Emacs ERRORS (no display). Every
operation that creates then inspects/modifies a frame therefore diverges: GNU
returns `(errored . error)`, Neomacs returns the value.

Covered operations: basic make-frame, make-frame with params
(name/width/height/foreground-color/background-color/minibuffer/vertical-scroll-bars/
menu-bar-lines/cursor-color/internal-border-width/fullscreen), delete-frame,
select-frame/focus-frame/raise-frame/iconify-frame/make-frame-invisible/visible,
frame-root-window/first-window/selected-window/minibuffer-window of new frame,
window-list/set-frame-selected-window/split-window on new frame, frame-visible-p,
modify-frame-parameters, current-frame-configuration, frames-on-display-list,
filtered-frame-list, frame-name sequence (F/F2/F3), multiple make-frame.

## Theme 2 — frame `display-type` differs
`(frame-parameter nil 'display-type)` returns `color` in Neomacs vs `mono` in
GNU under the same tty batch environment. `background-mode` (`dark`) and
`window-system` (`nil`) agree.

## Theme 3 — window-object printed ids differ
Raw window objects print as `#<window N>` where Neomacs uses large/pointer
ids (`#<window 281479271677952>`) and GNU uses small sequential ids
(`#<window 2>`). This is a window-numbering/identity difference (mostly noise
when comparing printed forms; reframed tests compare behaviorally via counts/
eq/edges to avoid it).

## Coverage (passes): window model is otherwise solid
split-window (vertical/horizontal), delete-other-windows, count-windows,
window-list, window-tree, window-edges/inside-edges/pixel-edges, window-total/
body/mode-line size, window-buffer/set-window-buffer, get-buffer-window/
get-lru-window/get-mru-window, walk-windows, window parameters, window-dedicated-p,
window configuration round-trip, save-window-excursion, balance-windows,
window-combined-p, terminal-live-p/terminal-name, frame-width/height, 16 of 18
common frame parameters (all but display-type), frame-basics/first/root-window.

## Files
`divergence_window_frame.rs` (calibration), `divergence_window_frame2.rs`,
`divergence_window_frame3.rs`.

## Deliberate startup divergence — Linux `-d`/`--display` mutates the C process environment
When `-d` / `--display` / `-display` is passed on Linux GUI startup, Neomacs
updates the real C process environment (`DISPLAY` for X11 display targets;
`WAYLAND_DISPLAY` plus removing `WAYLAND_SOCKET` and marking any inherited
socket fd `FD_CLOEXEC` for Wayland targets) single-threaded before worker
threads spawn (`display_identity::apply_explicit_display_before_threads`).
`winit 0.30`'s X11 backend calls `XOpenDisplay(NULL)` and its Wayland backend
calls `wayland_client::Connection::connect_to_env()`, both of which read the C
process environment rather than accepting an explicit display string. GNU Emacs
instead passes `--display` to `XOpenDisplay`/`gtk_init` and only updates Lisp's
`process-environment` inside `x-handle-display` (`lisp/term/common-win.el:150-158`),
so `initial-environment` and C-level subprocess inheritance observe the `-d`
value in Neomacs where GNU preserves the pre-`-d` C environment.
