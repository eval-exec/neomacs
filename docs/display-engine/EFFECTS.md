# Renderer effects

Every renderer effect is an ordinary Emacs customization option from
`neomacs-effects.el`.  An effect has its own typed property set; unrelated
effects do not pretend to share one universal options struct.

Decorative gallery effects have one option per effect, holding that effect's
property plist:

```elisp
(setopt neomacs-effect-cursor-glow
        '(:enabled t :color "#66CCFF" :radius 48))

(neomacs-effect-get 'cursor-glow)
(neomacs-effect-names)
```

`neomacs-effect-names` accepts an optional discovery scope: `shader` lists
renderer shader configs, `cursor` lists configs valid in a buffer-local cursor
profile, and `behavior` lists cursor/window animation policy.  With no scope it
returns the complete `VisualConfig` registry.  `neomacs-effect-get` and
`neomacs-effect-schema` remain available for inspection.

Animation behavior has one option per property.  Window layout animation
and buffer switches ship off.  The example opts into those families and
tunes the window spring.  Cursor motion and the cursor color cycle are
already on and are tuned in place:

```elisp
(setopt neomacs-window-animations-enabled t
        neomacs-window-animations-stiffness 800
        neomacs-window-animations-damping-ratio 1.0
        neomacs-child-frame-animations-enabled t
        neomacs-cursor-size-transition-enabled t
        neomacs-buffer-transition-enabled t
        neomacs-scroll-transition-enabled t)

(setopt neomacs-cursor-motion-enabled t
        neomacs-cursor-motion-speed 2.4
        neomacs-cursor-motion-style 'critically-damped-spring
        neomacs-cursor-motion-duration 0.15
        neomacs-cursor-motion-trail-size 0.7)
(setopt neomacs-cursor-blink-enabled t
        neomacs-cursor-blink-interval 0.5)
;; `slide` here is a change from the page-curl default.
(setopt neomacs-buffer-transition-duration 0.2
        neomacs-buffer-transition-effect 'slide
        neomacs-buffer-transition-easing 'ease-out-quad
        neomacs-buffer-transition-axis 'auto
        neomacs-buffer-transition-direction 'forward)
(setopt neomacs-scroll-transition-duration 0.15
        neomacs-scroll-transition-effect 'page-curl
        neomacs-scroll-transition-easing 'spring)
```

Each option has a Custom type, so `M-x customize-group RET neomacs RET` shows
the accepted values.  The customization group is `neomacs`.  There is no group
named `neomacs-effects`.  The groups under it are `neomacs-window-animation`,
`neomacs-child-frame`, `neomacs-cursor`, `neomacs-transitions`, and
`neomacs-effects-gallery`.  Gallery plists use the kebab-case property names
reported by `neomacs-effect-schema`; colors are sRGB `#RRGGBB` or
`#RRGGBBAA` strings, and durations are seconds except fields named `-ms`.
`neomacs--effect-set` rejects a bad value (wrong type, invalid color, out of
range).  The option setter wraps that call in `ignore-errors`, so the
rejection is dropped and `setopt` does not signal.  Time fields are converted
to and from the renderer's `Duration` at the protocol boundary.  The window
and child-frame slowdown multipliers are separate: the renderer clamps those
sampled values to 0.05–20.

## Defaults

Cursor motion, cursor blink, and the cursor color cycle run by default.
A layout change is instant until `neomacs-window-animations-enabled` is on.
The motion then is one spring (`neomacs-window-animations-stiffness` 800,
`neomacs-window-animations-damping-ratio` 1.0): the boxes move, a window
that stays keeps its picture clipped and opaque.  A window that opens
scales on both axes.  The card starts at half the finished window, or
smaller when the ground its neighbour has given up is narrower than half,
and it meets that moving edge.  With no retreating neighbour the card stays
centered on its slot.  A window that closes scales and fades the same way
in reverse, under those windows, so it shows only in the ground they have
not reached.  A border and shadow — shades of the frame background —
show only while it is not yet full size.  A buffer switch is instant.
`neomacs-buffer-transition-effect` is `page-curl` (0.2 seconds; the page
peels from a corner, and the back of the sheet is a shade of the frame
background) and applies once `neomacs-buffer-transition-enabled` is on.
`neomacs-buffer-transition-mode` toggles that option.  Window-layout
animations, child-frame animations, buffer transitions, scroll transitions,
cursor-size transitions, and the decorative gallery start off.
Cursor blink follows GNU's `blink-cursor-mode` rather than an effect
default.  Setting `neomacs-cursor-blink-enabled` directly overrides that
mirror until `blink-cursor-mode` or `blink-cursor-interval` next changes.
`(blink-cursor-mode -1)` turns blinking off.  Setting
`neomacs-window-animations-enabled` to t keeps the offscreen texture ring.
`neomacs-window-animations-mode` toggles that option, and
`neomacs-child-frame-animations-mode` does the same for popups.
`neomacs-window-animations-slowdown` only stretches the same spring.

`neomacs-visual-effects-mode` is a global minor mode and defaults to on.
Turn it off and no Neomacs-only animation or decorative effect is allowed,
including a buffer-local `neomacs-cursor-effect` and an installed frame
shader.  The individual options stay as you set them.  Turning the mode
back on allows them again.  The mode variable is that boolean.  Cursor
blink is not part of that switch.

## Cursor color cycling

Cursor color cycling is enabled by default. A focused, visible cursor keeps a
standing compositor-only animation demand at 24 Hz (capped to the display
cadence). It pauses while the frame is unfocused, during the blink-off phase
and for hollow cursors. On battery-sensitive machines, opt out through Custom:

```elisp
(customize-set-variable 'neomacs-effect-cursor-color-cycle
                        '(:enabled nil))
```

Use `:enabled t` to turn it back on, and `:fps` to change the animation rate.

### Default cursor motion

Cursor motion defaults to the `neovide` style in both Lisp and the renderer:

```elisp
(setopt neomacs-cursor-motion-enabled t
        neomacs-cursor-motion-style 'neovide
        neomacs-cursor-motion-duration 0.06
        neomacs-cursor-motion-trail-size 0.7
        neomacs-cursor-motion-distance-length-adjust t)
```

This follows Neovide's cursor implementation at commit `2f922dd`: each corner
uses exponential ease-out, with a base duration of 60 ms multiplied by the
base-10 logarithm of its initial distance to the destination center in pixels.
Leading corners advance faster than trailing corners, creating a stretching
quadrilateral. Consequently, 60 ms is a base parameter, not a fixed arrival
time. The speed multiplier is unused by this mode. Cursor particle effects
remain disabled by default. Rendering and editor-specific cursor shapes still
use Neomacs's renderer.

Other motion styles remain available: `exponential`, `critically-damped-spring`,
`linear`, `ease-out-quad`, `ease-out-cubic`, `ease-out-expo`, and
`ease-in-out-cubic`. The plain `ease-out-expo` style moves one rectangle;
`neovide` independently animates its corners.

### Applying settings

Set options directly with `setopt`, `customize-set-variable`, or `M-x
customize-group RET neomacs RET`; each option's `:set` function pushes its
value to the renderer.  There is no whole-profile function: the former
`neomacs-effects-apply` and `neomacs-effect-set` entry points no longer exist.

`neomacs-cursor-effect` accepts one cursor-effect entry or a list of entries
in the effect/plist format as a buffer-local variable or window parameter.
The layout engine validates it through the same protocol registry used by
global configuration.

## Ownership and update flow

1. `VisualConfig` in `neomacs-display-protocol` is the typed control-plane
   source of truth.  It contains the focused renderer `EffectsConfig` plus
   cursor and transition policy configs.
2. The evaluator owns the desired `VisualConfig`.  It validates an update on
   a clone and commits only after the display host accepts the new snapshot.
3. `ConfigCommand::SetVisualConfig` sends that complete snapshot to the render
   thread.  The render thread distributes it to its shader, cursor, and
   transition subsystems and marks the display dirty.
4. The renderer owns transient execution state such as particles and elapsed
   animation time; it does not define the user-facing configuration API.

The registry is derived from the serialized shape of `EffectsConfig`, so
adding a normal field to a new effect config does not require another Lisp
setter, positional decoder, command variant, or match table.  Adapters exist
only where a public value deliberately differs from Rust storage: colors,
durations, and the variable-length indent-guide color list.  Such adapters
must have focused round-trip tests.

Effect updates are control-plane operations, not frame-loop operations.  The
small serialization cost buys one source of truth and strict, atomic
validation without affecting rendering performance.

When enabled, cursor color cycling is driven by the centralized frame scheduler,
not an Elisp timer.  Its `:fps` setting defaults to 24 and is capped to the
current display rate.  Frames use compositor-only cursor damage, and color is
derived from elapsed presentation time, so missed or deliberately skipped
ticks do not change the animation speed.  Demand pauses while the window is
unfocused or cursors are blinked off.  Hollow cursor visuals do not contribute
to the frame rate; split windows use the fastest enabled non-hollow cursor.
