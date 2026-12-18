# Milestone 4 notes: ICCCM, EWMH, workspaces, and monitor behavior

**Status:** Implemented.  EWMH/ICCCM root and client properties, window types,
workspace switching, hints, and RandR/monitor geometry are covered by the
nested-X client and workspace probes.  The floating resize gap is fixed:
Neomacs now defaults to the GNU redisplay-hook driver (section 7).  Remaining
items are listed in section 8.

## 1. EWMH / ICCCM coverage (passing)

`crates/neomacs-gui-tests/fixtures/exwm/exwm-client-probe.el` now asserts:

- `_NET_SUPPORTING_WM_CHECK` is a window that points back at itself.
- `_NET_SUPPORTED` advertises the EWMH atoms (46 in the fixture).
- `_NET_NUMBER_OF_DESKTOPS` and `_NET_CURRENT_DESKTOP` are sane.
- `_NET_DESKTOP_GEOMETRY` reports the screen size (1280x800) and
  `_NET_DESKTOP_VIEWPORT` covers every desktop.
- `_NET_ACTIVE_WINDOW` is a window.
- `_NET_CLIENT_LIST` and `_NET_CLIENT_LIST_STACKING` contain the managed
  client.
- ICCCM `WM_STATE` is `NormalState` (1) for the managed client.
- `_NET_WORKAREA` is **absent**, matching upstream EXWM (it is commented out
  of EXWM's `set-_NET_SUPPORTED` list).

Run:

```sh
NEOMACS_REQUIRE_EXWM=1 cargo test -p neomacs-gui-tests --test gui -- exwm_manages_external_client_lifecycle
NEOMACS_REQUIRE_EXWM=1 cargo test -p neomacs-gui-tests --test gui -- exwm_manages_workspaces_window_types_and_randr
```

The workspace probe covers the M4 follow-ups: `_NET_WM_STATE`/window types,
ICCCM hints and transient relationships, `_NET_WM_DESKTOP`, workspace
switching, EWMH root properties, RandR/monitor geometry, and the
absent-extension fallback (see
[`milestone-4-workspaces-notes.md`](./milestone-4-workspaces-notes.md) §6).

## 2. Floating / transient (now passing)

Fixed by defaulting to the GNU redisplay-hook driver (section 7); the client
probe's floating checks are unconditional again.

What works now (after the "expose real X11 window ids" merge):

- `make-frame` returns real `window-id`/`outer-window-id`s.
- `exwm-floating--set-floating` gets a live `exwm--floating-frame` and a
  `_NET_WM_WINDOW_TYPE_DIALOG` client is managed.
- Neomacs **does** apply an externally issued X `ConfigureWindow`: once the
  render thread processes the configure, `WindowResize` updates the frame's
  pixel size *and* its window tree, and `window-size-change-functions` fires
  for the floating frame (observed as `wscf=(2097163)`).
- Calling `exwm-layout--show`/`exwm-layout--refresh` for the floating frame
  resizes the client to the requested `500x400` (verified by the probe).

Gap (resolved): originally attributed to the ordering between Neomacs'
asynchronous external resize and EXWM's synchronous expectation.  The exact
root cause is the legacy redisplay skip gate hashing only the selected frame
(section 7); defaulting to the GNU redisplay-hook driver fixes it.

Evidence from the probe diagnostics:

- The frame-size-change hook fires for the floating frame with the correct
  `window-inside-absolute-pixel-edges` (e.g. 500x200).
- The floating client's buffer is *not* displayed in the workspace frame
  (`bufwin=nil`), so a workspace refresh is not what moves it back.
- After the client's `ConfigureRequest`, the client is still 1280x341 while
  the Emacs window inside the floating frame is 500x200.
- An explicit `exwm-layout--refresh`/`exwm-layout--show` then sets the client
  to the requested 500x400.

Candidate fix: when Lisp queries a GUI frame's geometry, reconcile the frame
with the real X window geometry (or wait for the pending external configure),
so the initial `exwm-layout--show` inside `exwm-floating--set-floating` sees
the final size.  GNU gets this through its synchronous X event handling.

## 3. Open questions / candidate bugs

- The exploratory `make-frame` probe used to run between `set-floating` and
  the resize check repointed `exwm-workspace--current` to a new frame, which
  made EXWM *hide* (not resize) the floating client.  That probe has been
  removed; `exwm--frame` and `exwm-workspace--current` now agree.
- `frame-edges` follows the synced pixel width/height but keeps the Lisp
  `left`/`top`, so an external move is not reflected in the frame position.
  **Fixed:** `frame-edges`/`frame-geometry` now query the live root position
  from the X server (`TranslateCoordinates`); see
  [`floating-position-notes.md`](./floating-position-notes.md).  This is the
  root cause of the interactive "floating pop-up stays black / no window on the
  second monitor" reports.
- The floating frame was tiled to the whole workspace body (`1256x264` instead
  of the requested `300x268`) because Neomacs created the frame's native window
  as an ordinary managed window: EXWM's `MapRequest` handler adopted Neomacs's
  own floating frame as a client.  **Fixed:** frame creation now honors GNU's
  `x-no-window-manager` and creates the window override-redirect; see
  [`floating-override-redirect-notes.md`](./floating-override-redirect-notes.md).
  This is the root cause of the interactive "floating frame's bottom/right
  edges extend past the screen" report.

## 4. Next steps (completed)

1. (Done) The GNU redisplay-hook driver is now the default, so the floating
   resize check passes; the remaining legacy work is tracked in
   `redisplay-legacy-research.md`.
2. (Done) `_NET_WM_STATE`/window-type and `_NET_WM_DESKTOP` client checks are
   in `exwm-workspace-probe.el` and `exwm-client-probe.el`.
3. (Done) Workspace switching and root EWMH synchronization
   (`_NET_CURRENT_DESKTOP`, `_NET_CLIENT_LIST` after a move) are covered by
   `exwm-workspace-probe.el`.
4. (Done) RandR/monitor-layout refresh, a virtual second RandR 1.5 monitor,
   and the absent-extension fallback are covered by
   `exwm-workspace-probe.el`; manual real multi-monitor sessions also work.
   A physical CRTC/output hotplug is still not automated (section 8).

## 5. split-window layout propagation (passing)

Question under test: after `split-window` shrinks the tiled client's Emacs
window, does the client X window re-fit without an input event?

`excp--split-*` in `exwm-client-probe.el` now:

1. selects the Emacs window showing the tiled M2 client and records its X
   `GetGeometry` reply,
2. calls `split-window` and puts a different buffer in the new window so the
   client is shown in exactly one window,
3. reads the client geometry *synchronously* right after `split-window`
   (`immediate`),
4. captures it again at the next command-loop iteration (`before-sleep`),
   before any explicit `sit-for`, X input, or `exwm-layout--refresh`,
5. then pumps with `sleep-for` (no redisplay), `sit-for` (redisplay), an XTEST
   key tap, and finally an explicit `exwm-layout--refresh`.

Observed diagnostic (default policy):

```
split diag: before=(0 51 1280 545) emacs-edges=(0 51 1280 545)
split diag: immediate=(0 51 1280 545) wcch=5 wscf=5 emacs-edges-after-split=(0 51 1280 264) window-count=2
split diag: before-sleep=(0 51 1280 264) after-sleep=(0 51 1280 264) wcch=6 wscf=6
split diag: after-pump=(0 51 1280 264) wcch=6 wscf=6
split diag: injected XTEST keycode=53
split diag: after-input=(0 51 1280 264) wcch=6 wscf=6
split diag: after-refresh=(0 51 1280 264)
```

Conclusion: **Neomacs is correct here.**  The X client is re-fitted by EXWM's
redisplay window-change hooks (`window-configuration-change-hook` /
`window-size-change-functions`, both mapped to `exwm-layout--refresh`), and
Neomacs runs those from the command loop's input-wait redisplay
(`read_char` -> `redisplay_for_input_wait` -> `redisplay` -> legacy
`run_redisplay_window_change_hooks`).  In the probe's timer-driven stages the
command loop's own redisplay already re-fits the client (`before-sleep`) with
no input event at all: between `split-window` (`wcch=5`) and the next stage
(`wcch=6`, geometry updated) only a redisplay happened.  `sleep-for` does not
redisplay and changes nothing further; `sit-for`/`redisplay`, the XTEST tap,
and an explicit `exwm-layout--refresh` are all equivalent triggers.  The check
asserts the correct GNU invariant:

- `split: client is unchanged before any redisplay` -- the X window is not
  moved synchronously by `split-window`,
- `split: command-loop redisplay re-fits the client without input` -- the
  input-wait redisplay re-fits it,
- `split: redisplay re-fits the client without input` -- the final geometry
  matches the shrunken Emacs window.

This result is on the GNU redisplay-hook path, which is now unconditional;
the legacy path was retired.

### Why the interactive report was not reproducible

> **Correction (see `interactive-input-notes.md`).**  The interactive report
> *was* real, but not in the code path this probe exercises.  This probe drives
> the relayout with timer/`sit-for` stages and never enters the command loop's
> own blocking read while a grabbed key sequence is requeued.  Interactively,
> EXWM's XELB process filter appends to `unread-command-events` during that
> read, and the `DisplayActivity` wake gate (below) suppressed the return for
> the command loop's unbounded read because idle auto-save/display maintenance
> had made the wait deadline finite.  Fixed by gating on the read's own end
> time (`command_read_unbounded`) instead of the wait deadline; regression at
> `exwm_grabbed_key_requeue_runs_without_pointer_event` in
`crates/neomacs-gui-tests/tests/exwm_support.rs`.

The user-visible cue "resizes when I click out" is a *redisplay* cue, not an
*input* cue: the relayout is redisplay-driven (as in GNU), and the command
loop already redisplays on the input wait, so no click should be required.  A
click is one way to force another redisplay, but it is not the gate in the
code path this probe exercises.  The genuine remaining ordering gap is the
floating/transient path in section 2, not `split-window`.

## 6. How to run

```sh
cargo xtask fresh-build --profile release-fast
NEOMACS_REQUIRE_EXWM=1 cargo test -p neomacs-gui-tests --test gui -- exwm_
```

## 7. Floating resize: exact root cause and fix (redisplay-hook driver)

**Status: fixed.**  The GNU redisplay-hook path is unconditional in the current
tree; the legacy redisplay policy and the `NEOMACS_REDISPLAY_GNU_HOOKS` /
`EXWM_EXPECT_FLOATING` knobs were retired, and the floating checks run
unconditionally.  The legacy comparison below is historical background.

### Historical pre-retirement experiment

The legacy driver and the environment knobs used here no longer exist in
current source; the GNU redisplay-hook path is unconditional and the floating
checks run unconditionally.

| probe | driver | historical result |
| --- | --- | --- |
| default (no env) | legacy | `HARNESS-RESULT: exwm-client PASS (47 checks)` |
| the floating checks | legacy | `FAIL (1)` -- expected `(500 400)`, got `(1280 128)` |
| default (no env) | the GNU redisplay-hook path | `PASS (47 checks)` |
| the floating checks | the GNU redisplay-hook path | `PASS (51 checks)` -- `(:ok (500 400))` |

### Root cause: the legacy redisplay skip ignores non-selected frames

The floating frame (`exwm--floating-frame`) is never the selected frame; the
workspace frame is (`floating resize diag: current=2097156 exwm-frame=2097156`,
while the floating frame is `2097163`).

1. EXWM's `ConfigureRequest` handler only resizes the *frame*
   (`docs/exwm/exwm/exwm-manage.el:676`; the floating branch at the end calls
   `exwm--set-geometry frame-id ...`).  It does not resize the client window
   directly; the client is re-fitted by `exwm-layout--show`
   (`docs/exwm/exwm/exwm-layout.el:115`), which EXWM runs from
   `window-size-change-functions` / `window-configuration-change-hook` via
   `exwm-layout--refresh` (`docs/exwm/exwm/exwm-layout.el:314`, `:648`).
2. Neomacs applies the external frame `ConfigureWindow` on the render thread
   (`crates/neomacs-display-runtime/src/render_thread/surface_resize.rs:59`
   `apply_native_surface_resize` -> `InputEvent::WindowResize`) and the core
   installs it in `apply_resize_input_event_in_keyboard_runtime`
   (`crates/neovm-eval/src/emacs_core/runtime/eval/keyboard.rs:2852`), which updates the frame's window
   tree.  That is the state EXWM's hook must see.
3. The command loop's input-wait redisplay only reaches
   `run_redisplay_window_change_hooks`
   (`crates/neovm-core/src/emacs_core/runtime/eval/command_loop.rs:1807`,
   `crates/neovm-core/src/emacs_core/lisp/native/builtins/hooks.rs:318`) if
   `redisplay_with_force` does not early-return.  The early-return gate
   (`command_loop.rs:1777`) compares
   `last_redisplay_signature == redisplay_signature()`, and
   `redisplay_signature` (`command_loop.rs:1935`) serializes **only the
   selected frame** (its `frame` field is built from `selected_frame`, and the
   legacy driver's real window-change detection happens later, inside
   `run_redisplay_window_change_hooks_inner`, `hooks.rs:339`).
   The floating frame's window-tree change is therefore invisible to the gate,
   the redisplay is skipped (`redisplay skipped: visible state unchanged`),
   and the hook never runs before the probe reads the client 1.0 s later.
   The client keeps its creation-time geometry `1280x128`, although the Emacs
   window inside the floating frame is already `500x400`
   (`floating resize diag: ... win=(-100000 -39949 -99500 -39549)`).
4. With the GNU redisplay-hook path, step 3 goes through
   `gnu_mark_frame_redisplay` / `gnu_mark_frame_window_change`
   (`crates/neovm-core/src/emacs_core/runtime/eval/redisplay_hooks.rs:465`,
   `:474`) via `sync_pending_resize_events` (`keyboard.rs:4030`), the frame
   change participates in the redisplay decision, the hooks run, and the
   client becomes `500x400` before the check.

Secondary observation from the same run: if the legacy path is *forced* to
redisplay (`sit-for`, `exwm-layout--refresh`), it re-fits the client but to
`500x349` instead of `500x400`.  The missing 51 px is exactly the frame's top
chrome (`chrome_top_height`), which suggests the legacy layout path also
subtracts the top chrome twice somewhere between `resize_pixelwise`
(`crates/neovm-core/src/window/mod.rs:5899`), `sync_window_area_bounds`
(`window/mod.rs:4967`) and `window_area_bounds_with_chrome`
(`window/mod.rs:4921`).  The GNU driver does not show this, so fixing the skip
gate above is the primary change; the 51 px discrepancy should be re-checked
afterwards.

### Change (committed)

1. **Demonstrated:** make the GNU redisplay-hook driver the default for the
   GUI path, i.e. flip the `parse_redisplay_hooks` fallback
   (`redisplay_hooks.rs:49`, currently `_ => RedisplayHookPolicy::Legacy`) or
   the `gnu_redisplay_hooks_enabled` policy default.  With
   the GNU redisplay-hook path both the default `PASS (47)` and the floating
   `PASS (51)` hold, so this is sufficient and non-regressing for these probes.
2. **Minimal legacy alternative:** include non-selected frames with pending
   window-tree changes in the redisplay decision -- e.g. carry the resize
   `publications` produced by
   `apply_resize_input_event_in_keyboard_runtime` (`keyboard.rs:2942`) into a
   legacy `frame.window_hook_record`-dirty predicate, and let the skip gate at
   `command_loop.rs:1777` see it (or set `last_redisplay_signature = None` when
   a resize was applied).  This needs its own layout pass to avoid the 51 px
   shrink described above.

The GNU redisplay-hook driver is now the only active policy on the GUI path in
this tree; the legacy driver and its environment switches were removed.  The
workspace probe and the non-EXWM GUI suite cover the shared redisplay path.

## 8. Remaining gaps

- **Physical monitor hotplug**: real multi-monitor sessions work, and the
  probe exercises a real RandR 1.5 monitor rectangle via `xcb:randr:SetMonitor`
  on a single Xvfb screen, but a physical output/CRTC hotplug is not automated.
- **`_NET_WORKAREA`**: intentionally absent, matching upstream EXWM (it is not
  advertised in EXWM's `_NET_SUPPORTED`).
- **`_NET_WM_STATE_ABOVE`**: upstream EXWM does not implement it; the probe
  asserts its absence.
- **Milestone 5** remains open: CI coverage for the nested-X suite,
  representative GTK/Qt/transient clients, diagnostics/user documentation, and
  release gating against non-EXWM GUI sessions.
