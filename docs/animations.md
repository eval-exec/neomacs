# Animations

Animations run on the GPU render thread independently of Emacs redisplay. The centralized
frame scheduler drives interactive animation up to the display rate while allowing ambient
effects to declare a lower cadence; cursor color cycling defaults to 24 Hz when enabled.
Everything is configurable from Elisp — see [Configuration](#configuration).

By default cursor motion, cursor blink, and the cursor color cycle run.
A layout change is instant until `neomacs-window-animations-mode` is on.
The motion then is one spring: the boxes move, a window that stays keeps
its picture clipped and opaque, and a window that opens scales on both
axes.  The card starts at half the finished window, or smaller when the
ground its neighbour has given up is narrower than half, and it meets that
moving edge.  With no retreating neighbour the card stays centered on its
slot.  A window that closes does the same scale and fade in reverse,
under those windows, so it shows only in the ground they have not
reached.  A border and shadow show only while it is not yet full
size.  A buffer switch is instant until `neomacs-buffer-transition-mode`
is on; the effect then turns a page.
Window-layout animations, child-frame animations, buffer transitions,
scroll transitions, cursor-size transitions, and the decorative gallery
start off.

`neomacs-visual-effects-mode` is a global minor mode and defaults to on, so
each effect keeps its own option. Turn it off and no Neomacs-only animation
or decorative effect is allowed. Cursor motion, the color cycle, the gallery,
transitions, window and child-frame animation, a buffer-local
`neomacs-cursor-effect`, and an installed frame shader all stop.
The individual options keep their values and apply again when the mode is
turned back on. Cursor blink still follows `blink-cursor-mode`. Per-face
`:box` border styles and an image spec's own `:animation` property are left
alone. The mode variable is the boolean; there is no separate option.

## Cursor

**8 particle/visual modes** (Neovide-inspired):

| Mode | Description |
|------|-------------|
| `none` | No animation, instant movement |
| `smooth` | Smooth interpolated movement (default) |
| `railgun` | Particles shoot backward from cursor |
| `torpedo` | Comet-like trail follows cursor |
| `pixiedust` | Sparkly particles scatter around cursor |
| `sonicboom` | Shockwave ring expands from cursor |
| `ripple` | Concentric rings emanate outward |
| `wireframe` | Animated outline glow |

**7 movement styles** controlling how the cursor interpolates between positions:

| Style | Description |
|-------|-------------|
| `exponential` | Smooth deceleration, no fixed duration (uses speed param) |
| `spring` | Critically-damped spring, Neovide-like feel (default) |
| `ease-out-quad` | Gentle deceleration curve |
| `ease-out-cubic` | Stronger deceleration curve |
| `ease-out-expo` | Sharp deceleration curve |
| `ease-in-out-cubic` | Smooth S-curve |
| `linear` | Constant speed |

The spring style also supports a **4-corner trail effect** where leading corners snap
ahead and trailing corners stretch behind, controlled by a `trail-size` parameter (0.0-1.0).

## Buffer Switch

A buffer switch is instant until `neomacs-buffer-transition-enabled` is on.
The effect then is a page turn (`page-curl`).  The outgoing buffer peels
from a corner and the incoming buffer is already underneath.  `auto` is
horizontal; `forward` picks up the bottom-right corner and carries it off
the left side, and `backward` peels the bottom-left corner the other way.
The turn takes 0.2 seconds.  The back of the peeled sheet, its edge, and
the shadow along the crease are shades of the frame background (the default
face): light paper darkens and dark paper lightens.

`neomacs-buffer-transition-mode` and `neomacs-buffer-transition-enabled`
ship off.  Turn the mode on, or set the option to t, for a page turn.
Effect, duration, easing, axis, and direction are the feel.
The catalog in the scroll section is the same list.  Effect, orientation,
and direction are independent typed settings:

- `crossfade` and `scale-zoom` have no direction.
- `slide`, `parallax`, and `card-flip` support either axis. `auto` chooses the
  horizontal axis for buffer switches.
- `page-curl` resolves the selected axis and direction to a concrete edge.
- Effects whose geometry is intrinsically vertical or horizontal ignore an
  incompatible axis instead of receiving an invalid renderer state.

`forward` moves outgoing content left or up; `backward` reverses that motion.

## Scroll

Scroll transitions are off by default; set `neomacs-scroll-transition-enabled`
to use one.  **21 scroll animation effects** organized into categories:

| # | Effect | Category | Description |
|---|--------|----------|-------------|
| 0 | `slide` | 2D | Content slides in scroll direction (default) |
| 1 | `crossfade` | 2D | Alpha blend between old and new positions |
| 2 | `scale-zoom` | 2D | Destination zooms from 95% to 100% |
| 3 | `fade-edges` | 2D | Lines fade at viewport edges |
| 4 | `cascade` | 2D | Lines drop in with stagger delay |
| 5 | `parallax` | 2D | Layers scroll at different speeds |
| 6 | `tilt` | 3D | Subtle 3D perspective tilt |
| 7 | `page-curl` | 3D | Page peels from a corner, like a book |
| 8 | `card-flip` | 3D | Card flips around X-axis |
| 9 | `cylinder-roll` | 3D | Content wraps around cylinder |
| 10 | `wobbly` | Deformation | Jelly-like deformation |
| 11 | `wave` | Deformation | Sine-wave distortion |
| 12 | `per-line-spring` | Deformation | Each line springs independently |
| 13 | `liquid` | Deformation | Noise-based fluid distortion |
| 14 | `motion-blur` | Post-process | Vertical blur during scroll |
| 15 | `chromatic-aberration` | Post-process | RGB channel separation |
| 16 | `ghost-trails` | Post-process | Semi-transparent afterimages |
| 17 | `color-temperature` | Post-process | Warm/cool tint by direction |
| 18 | `crt-scanlines` | Post-process | Retro scanline overlay |
| 19 | `depth-of-field` | Post-process | Center sharp, edges dim |
| 20 | `typewriter-reveal` | Creative | Lines appear left-to-right |

**5 scroll easing functions:**

| # | Easing | Description |
|---|--------|-------------|
| 0 | `ease-out-quad` | Standard deceleration (default) |
| 1 | `ease-out-cubic` | Stronger deceleration |
| 2 | `spring` | Critically damped spring with overshoot |
| 3 | `linear` | Constant speed |
| 4 | `ease-in-out-cubic` | Smooth S-curve |

## Configuration

Every option below is an ordinary `defcustom` in `neomacs-effects.el`; there is
no profile function to call.  `M-x customize-group RET neomacs RET` exposes the
same options with typed widgets.  The customization group is `neomacs`.  There
is no group named `neomacs-effects`.  The groups under it are
`neomacs-window-animation`, `neomacs-child-frame`, `neomacs-cursor`,
`neomacs-transitions`, and `neomacs-effects-gallery`.

`neomacs-window-animations-enabled` ships nil, so a layout change is instant
and the offscreen texture ring is not kept.  Setting it to t animates the
change and keeps that ring (two full-frame textures and one extra blit per
frame).  `neomacs-child-frame-animations-enabled` is the same kind of switch
for popups, and it ships nil.  `neomacs-window-animations-mode` and
`neomacs-child-frame-animations-mode` toggle those options.
`neomacs-buffer-transition-mode` toggles `neomacs-buffer-transition-enabled`.

`neomacs-window-animations-stiffness` (default 800) and
`neomacs-window-animations-damping-ratio` (default 1.0, critically damped)
are the layout spring.  `neomacs-window-animations-slowdown` and
`neomacs-child-frame-animations-slowdown` multiply the length of that
family so it can be watched.  `1.0` is normal speed.  The renderer clamps
the multiplier to 0.05–20.  Slowdown is not a fourth feel control.

Cursor blink follows `blink-cursor-mode`.  `(blink-cursor-mode -1)` turns it
off.  `neomacs-cursor-blink-enabled` overrides that mirror until
`blink-cursor-mode` or `blink-cursor-interval` next changes.

Each option's setter calls `neomacs--effect-set` inside `ignore-errors`.  The
renderer rejects a bad value, and the setter drops that error, so `setopt`
does not signal.

```elisp
;; One mode for every Neomacs-only animation and decorative effect.
;; On by default. Off disallows them without forgetting the options below.
(neomacs-visual-effects-mode -1)

;; Window animations ship off.  This opts in.  One spring moves the boxes.
;; A window that stays keeps an opaque picture clipped by the moving edges.
;; A window that opens fades in, and a window that closes fades out.
;; `neomacs-window-animations-mode' is the same switch.
(setopt neomacs-window-animations-enabled t
        neomacs-window-animations-stiffness 800
        neomacs-window-animations-damping-ratio 1.0)

;; Child-frame (popup) animations ship off.  This opts in.
;; `neomacs-child-frame-animations-mode' is the same switch.
(setopt neomacs-child-frame-animations-enabled t)

;; Cursor motion is on by default; tune it here.
(setopt neomacs-cursor-motion-speed 15.0
        neomacs-cursor-motion-style 'critically-damped-spring
        neomacs-cursor-motion-duration 0.15
        neomacs-cursor-motion-trail-size 0.7)

;; Cursor color cycling is on by default; turn it off with:
(customize-set-variable 'neomacs-effect-cursor-color-cycle '(:enabled nil))

;; Buffer switches ship off.  This opts in and changes the effect to a
;; slide.  Scroll transitions stay off; opt in here.
(setopt neomacs-buffer-transition-enabled t
        neomacs-buffer-transition-effect 'slide
        neomacs-buffer-transition-duration 0.2)
(setopt neomacs-scroll-transition-enabled t
        neomacs-scroll-transition-effect 'page-curl
        neomacs-scroll-transition-easing 'spring
        neomacs-scroll-transition-duration 0.15)

;; The decorative gallery is off by default.  Each effect is one option
;; holding that effect's property plist.
(setopt neomacs-effect-cursor-glow '(:enabled t :color "#66CCFF" :radius 48))
```

The old `neomacs-effects-apply` and `neomacs-effect-set` profile functions no
longer exist.  `neomacs-effect-get`, `neomacs-effect-names` and
`neomacs-effect-schema` remain available for inspecting the renderer's
registry.
