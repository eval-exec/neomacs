;;; neomacs-effects.el --- Customization for Neomacs visual effects  -*- lexical-binding: t; -*-

;; This file is part of Neomacs.

;;; Commentary:

;; Every renderer effect is configured through `defcustom', the way
;; `blink-cursor-interval' and friends are: one option per property, with a
;; type, a docstring and a group.  There is no public setter function.  Setting
;; an option with `setopt' or through \\[customize] is the whole interface.
;; (`setq' stores the value but does not push it to the renderer.)
;;
;; Animation defaults: window animations and buffer transitions are off.
;; A window layout change is instant until `neomacs-window-animations-mode'
;; is on.  The motion then is one spring.  A window that stays has its box
;; move, with the picture clipped and opaque.  A window that opens scales
;; on both axes.  The card starts at half size, or smaller when the gap is
;; narrower, inside the ground its neighbour has given up, and meets that
;; edge.  With no retreating neighbour it stays centered on its slot.  A
;; window that closes does the same in reverse, under the resize, so the two
;; do not share pixels.
;; A buffer switch is instant until `neomacs-buffer-transition-mode' is on.
;; The effect then is `page-curl': the outgoing buffer peels from a corner
;; and the new one is already underneath.  Child-frame animations, scroll
;; and cursor-size transitions, and the decorative gallery are off.  Cursor
;; motion and the cursor color cycle stay on, and cursor blink follows GNU's
;; `blink-cursor-mode'.
;; `neomacs-visual-effects-mode' is the global minor mode that allows every
;; Neomacs-only animation and decorative effect.  It ships on.  Turn it off
;; and none of them are allowed.  Each family master is a minor mode plus an
;; `-enabled' option.  The window master, the buffer master, and the
;; child-frame master ship nil.
;;
;; The properties themselves are defined in Rust and published by
;; `neomacs-effect-schema', which reports each property's kind, its bounds and,
;; for a symbol-valued property, the names it accepts.  The options below are
;; written against that schema, and `neomacs-effects--check-schema' verifies at
;; load time that they still match it — so a property renamed in Rust is a
;; warning here rather than a value that is silently ignored.

;;; Code:

(declare-function neomacs-effect-schema "neomacsterm.c" (effect))
(declare-function neomacs-effect-names "neomacsterm.c" (&optional scope))
(declare-function neomacs--effect-set "neomacsterm.c" (effect &rest properties))

(defgroup neomacs nil
  "The Neomacs renderer."
  :group 'frames
  :prefix "neomacs-")

(defgroup neomacs-window-animation nil
  "How a window layout change is animated.

A `split-window' or `delete-window' moves the window boxes.  A window that
stays on screen keeps its glyphs at their size: the picture is clipped by
the moving edge, and chrome rides that edge.  The mode line is the bottom
border, the header line and tab line are the top border, and the fringes,
margins, scroll bars and divider are the side borders.  A window that is
opening scales its finished picture on both axes, from half size or smaller
when the gap is narrower, and only inside the ground its neighbour has
given up.  It meets the moving edge.  With no retreating neighbour it stays
centered on its slot.
A window that is closing scales down toward half size and
fades out, under those windows, so the close shows only in the ground they
have not reached.  While it is not at full size it carries a border and a
shadow, both shades of the frame background, faded with the window.  Those
marks go away once it is full size.

One spring moves every box.  Emacs windows abut, so two clocks would
disagree about where their shared edge is, and a one-pixel gap on a moving
seam is far more visible than the motion itself.

`neomacs-window-animations-mode' and `neomacs-window-animations-enabled'
ship nil.  Stiffness and damping are the feel once the mode is on.  Slowdown
only stretches the same spring so it can be watched.  Turn the mode on, or
set the option to t, for the spring.  While it is nil a layout change is
instant."
  :group 'neomacs
  :prefix "neomacs-window-")

(defgroup neomacs-cursor nil
  "Cursor blinking, motion and size transitions."
  :group 'neomacs
  :prefix "neomacs-cursor-")

(defgroup neomacs-transitions nil
  "How a window's contents change.

A buffer switch is instant until the mode is on.  With `page-curl', the
outgoing buffer peels from a corner and the incoming buffer is already
underneath.  `auto' is horizontal, and `forward' carries the bottom-right
corner off the left side.

`neomacs-buffer-transition-mode' and `neomacs-buffer-transition-enabled'
ship nil.  Effect, duration, easing, axis and direction are the feel once
the mode is on.  Turn the mode on, or set the option to t, for a page turn.

Scroll stays off.  `neomacs-scroll-transition-enabled' opts in."
  :group 'neomacs
  :prefix "neomacs-")

(defun neomacs-effects--set (effect property value)
  "Push VALUE for PROPERTY of EFFECT to the renderer, if it is running.
Silently does nothing in batch mode or before the renderer exists, so that
loading a configuration file cannot fail for want of a display."
  (when (fboundp 'neomacs--effect-set)
    (ignore-errors (neomacs--effect-set effect property value))))

(define-minor-mode neomacs-visual-effects-mode
  "Allow Neomacs-only animations and decorative effects.

When on, the default, each effect uses its own option.  Cursor motion and
the cursor color cycle are on.  Window and child-frame animations, buffer
and scroll transitions, cursor-size transitions, and the decorative gallery
stay at their own defaults.

When off, none of those are allowed, including a buffer-local
`neomacs-cursor-effect' and an installed frame shader.  The individual
options keep the values you set.  Turning the mode back on allows them
again.  Cursor blinking is GNU behavior and still follows
`blink-cursor-mode'.

Per-face `:box' border styles, such as `animated-rainbow', and an image
spec's own `:animation' property are left as you set them.  Smooth
touchpad scrolling is `pixel-scroll-precision-mode', which GNU Emacs also
has, and this mode does not change it.

This is a global minor mode.  The variable of the same name is the
boolean, and there is no separate option.  Call this command, or use
`setopt' or Customize, to change it."
  :global t
  :init-value t
  :lighter nil
  :group 'neomacs
  (neomacs-effects--set 'visual-effects :enabled
                        neomacs-visual-effects-mode))

(defmacro neomacs-effects--defslot (slot summary occasion &rest defaults)
  "Define the options of animation SLOT.

SUMMARY names what the slot animates and OCCASION when it happens; both are
woven into each option's docstring.  DEFAULTS is a plist of the properties
whose default differs from the shared one.

A macro rather than hand-copied options because the child-frame slots are
parallel — they take the same properties, meaning the same things — and
hand-copied docstrings would drift apart at the first edit.  Window layout
is not one of these slots: it is the single spring on
`neomacs-window-animations-enabled'.

DEFAULTS also accepts keys that shape the options rather than the slot:
`:group' overrides the customization group (default `neomacs-window-animation');
`:master' names the master option the `enabled' docstring points at
(default `neomacs-window-animations-enabled'); `:enabled-doc' replaces the
paragraph about the offscreen composition ring, which only applies to slots
whose animation reads the previous frame; `:slide' non-nil adds the slot's
`slide-pixels' option; `:scale' non-nil adds the slot's `scale-from' option.
A slot that does not pass those keys does not publish them."
  (let* ((name (symbol-name slot))
         (sym (lambda (property) (intern (format "neomacs-%s-%s" name property))))
         ;; A quoted value in the caller's plist arrives here as
         ;; `(quote SYM)'; unwrap it so the defgroup symbol itself is
         ;; spliced back quoted.
         (unquote (lambda (value)
                    (if (and (consp value) (eq (car value) 'quote))
                        (cadr value)
                      value)))
         (group (or (funcall unquote (plist-get defaults :group))
                    'neomacs-window-animation))
         (master (or (funcall unquote (plist-get defaults :master))
                     'neomacs-window-animations-enabled))
         (get (lambda (property fallback)
                (if (plist-member defaults property)
                    (plist-get defaults property)
                  fallback))))
    `(progn
       (defcustom ,(funcall sym "enabled") ,(funcall get :enabled t)
          ,(format "Whether %s is animated.
When nil, %s happens immediately.

This slot runs only while the master `%s' is non-nil.  Set that option
to t, or turn on its mode, to let this slot's value take effect.

%s"
                   summary occasion master
                   (or (plist-get defaults :enabled-doc)
                       "Turning every window-animation slot off individually also stops the
compositor from keeping the previous frame in a texture, which it must do to
animate from it; clearing only this slot does not, because the other slots
still need the previous picture."))
          :type 'boolean
          :group ',group
          :set (lambda (symbol value)
                 (set-default symbol value)
                 (neomacs-effects--set ',slot :enabled value)))

       (defcustom ,(funcall sym "kind") ,(funcall get :kind ''spring)
          ,(format "Which family of curve animates %s.

`easing' is a fixed-duration curve: it takes `neomacs-%s-duration' seconds and
follows `neomacs-%s-easing'.  `spring' is a second-order spring with no
duration at all — it is described by its stiffness and damping ratio, and
settles when it arrives." summary name name)
          :type '(choice (const :tag "Fixed-duration curve" easing)
                         (const :tag "Second-order spring" spring))
          :group ',group
          :set (lambda (symbol value)
                 (set-default symbol value)
                 (neomacs-effects--set ',slot :kind value)))

       (defcustom ,(funcall sym "duration") ,(funcall get :duration 0.15)
          ,(format "Seconds %s takes, when `neomacs-%s-kind' is `easing'.
Zero disables this slot, exactly as setting `neomacs-%s-enabled' to nil does.
Ignored for a spring, which has no duration." summary name name)
          :type 'number
          :group ',group
          :set (lambda (symbol value)
                 (set-default symbol value)
                 (neomacs-effects--set ',slot :duration value)))

       (defcustom ,(funcall sym "easing") ,(funcall get :easing ''ease-out-quad)
          ,(format "Curve shape for %s, when `neomacs-%s-kind' is `easing'.

`cubic-bezier' takes its control points from the four `neomacs-%s-bezier-*'
options, which lets a curve be transcribed directly from a niri configuration.
Note that `spring' here is a fixed curve *shaped* like a spring, and is not the
same thing as setting `neomacs-%s-kind' to `spring'." summary name name name)
          :type '(choice (const linear)
                         (const ease-out-quad)
                         (const ease-out-cubic)
                         (const ease-out-expo)
                         (const ease-in-out-cubic)
                         (const :tag "Spring-shaped curve" spring)
                         (const :tag "Custom cubic Bezier" cubic-bezier))
          :group ',group
          :set (lambda (symbol value)
                 (set-default symbol value)
                 (neomacs-effects--set ',slot :easing value)))

       ,@(let ((axes '(("bezier-x1" :bezier-x1 0.0 "first control point's time")
                       ("bezier-y1" :bezier-y1 0.0 "first control point's value")
                       ("bezier-x2" :bezier-x2 1.0 "second control point's time")
                       ("bezier-y2" :bezier-y2 1.0 "second control point's value"))))
           (mapcar
            (lambda (axis)
              (let ((property (nth 0 axis)) (keyword (nth 1 axis))
                    (default (nth 2 axis)) (what (nth 3 axis)))
                `(defcustom ,(funcall sym property) ,default
                   ,(format "The %s of the Bezier curve for %s.
Used only when `neomacs-%s-easing' is `cubic-bezier'.  These are the same four
numbers a niri configuration writes as `cubic-bezier(x1, y1, x2, y2)'.

Time is clamped to 0.0-1.0 so the curve stays solvable; value is deliberately
not, because overshooting past 1.0 is the point of a curve like
`cubic-bezier(0.34, 1.56, 0.64, 1.0)'." what summary name)
                   :type 'number
                   :group ',group
                   :set (lambda (symbol value)
                          (set-default symbol value)
                          (neomacs-effects--set ',slot ,keyword value)))))
            axes))

       (defcustom ,(funcall sym "damping-ratio") ,(funcall get :damping-ratio 1.0)
          ,(format "How %s settles, when `neomacs-%s-kind' is `spring'.

1.0 is critically damped: the fastest approach that never overshoots.  Below
1.0 the motion bounces past its destination before returning, and above 1.0 it
creeps in more slowly than it needs to.  Clamped to 0.1-10.0." summary name)
          :type 'number
          :group ',group
          :set (lambda (symbol value)
                 (set-default symbol value)
                 (neomacs-effects--set ',slot :damping-ratio value)))

       (defcustom ,(funcall sym "stiffness") ,(funcall get :stiffness 800)
          ,(format "How hard the spring pulls %s toward its destination.

Higher is faster.  With the default damping ratio, 800 settles in about a third
of a second.  This is the same number a niri configuration gives as
`stiffness', and it means the same thing." summary)
          :type 'integer
          :group ',group
          :set (lambda (symbol value)
                 (set-default symbol value)
                 (neomacs-effects--set ',slot :stiffness value)))

       ,@(append
          (when (plist-get defaults :slide)
            `((defcustom ,(funcall sym "slide-pixels")
                  ,(funcall get :slide 0.0)
                ,(format "How far %s displaces vertically while it animates.

An arriving frame starts this many logical pixels below its placement and
rises onto it; a departing frame falls this far while it fades.  Zero
reduces %s to a pure fade.  The displacement shares the slot's own curve,
so a spring-shaped slot overshoots through its placement and settles back."
                 summary name)
                :type 'number
                :group ',group
                :set (lambda (symbol value)
                       (set-default symbol value)
                       (neomacs-effects--set ',slot :slide-pixels value)))))
          (when (plist-get defaults :scale)
            `((defcustom ,(funcall sym "scale-from")
                  ,(funcall get :scale 1.0)
                ,(format "The scale %s starts from, as a fraction of its settled size.

1.0 scales nothing.  Below 1.0, an arriving frame grows from this fraction of
its size and a departing frame shrinks toward it, anchored at the frame's own
top-left so the picture grows outward from the point that anchored it.  The
scale shares the slot's own curve, unclamped like the slide: a spring's
overshoot past the settled size is the point." summary)
                :type 'number
                :group ',group
                :set (lambda (symbol value)
                       (set-default symbol value)
                       (neomacs-effects--set ',slot :scale-from value)))))))))

;;;; Child frames

(defgroup neomacs-child-frame nil
  "How a child frame's lifecycle is animated.

A child frame — a posframe, a Corfu or company popup — floats over its parent
frame instead of tiling with other windows, so its four slots are about the
frame's own lifecycle rather than about a layout: one for a popup appearing,
one for one being dismissed, one for one whose anchor moved, one for one whose
size changes.  Each slot is one curve, spring or easing.  No geometry is
shared with other panes, so each child frame runs its own clock freely.
Window layout is a different event: one spring.  A window that stays keeps
an opaque picture clipped by the moving edges.  A window that opens fades
in, and a window that closes fades out.

`open' and `close' are on when the master is on, but
`neomacs-child-frame-animations-enabled' ships nil, so all four slots are
dormant by default.  A popup fading in costs nothing beyond drawing the popup across
its own animation, and a dismissed popup's ground was always the parent frame
showing through.  A deleted window fades out under the neighbour that grows
over it, and a popup has no such neighbour.

`movement' and `resize' ship off, deliberately.  Both animate toward where
Emacs says the popup *will* be while it is not there yet, and a tooltip whose
tail points at one specific character reads a few pixels behind as a
positioning bug.  The exact default is stock behaviour; turn them on if your
popups are the kind that follow the cursor."
  :group 'neomacs
  :prefix "neomacs-child-frame-")

(neomacs-effects--defslot child-frame-open
  "a child frame appearing"
  "a popup is simply there on the next frame"
  :group 'neomacs-child-frame
  :master 'neomacs-child-frame-animations-enabled
  :enabled-doc "Nothing else needs to be composed offscreen for it."
  :kind 'easing :duration 0.15 :easing 'ease-out-expo :slide 8.0 :scale 1.0)

(neomacs-effects--defslot child-frame-close
  "a child frame going away"
  "a dismissed popup vanishes on the next frame"
  :group 'neomacs-child-frame
  :master 'neomacs-child-frame-animations-enabled
  :enabled-doc "Nothing else needs to be composed offscreen for it."
  :kind 'easing :duration 0.15 :easing 'ease-out-quad :slide 0.0 :scale 1.0)

(neomacs-effects--defslot child-frame-movement
  "a child frame whose anchor moved"
  "a re-anchored popup jumps to its new position"
  :group 'neomacs-child-frame
  :master 'neomacs-child-frame-animations-enabled
  :enabled nil
  :enabled-doc "Nothing else needs to be composed offscreen for it."
  :slide 0.0 :scale 1.0)

(neomacs-effects--defslot child-frame-resize
  "a child frame whose size changes"
  "a resized popup snaps to its new size"
  :group 'neomacs-child-frame
  :master 'neomacs-child-frame-animations-enabled
  :enabled nil
  :enabled-doc "Nothing else needs to be composed offscreen for it.
Turning this on today does nothing: the slot is wired for a future
content-crossfade, and until then a resize is instant, exactly as GNU Emacs
does it."
  :slide 0.0 :scale 1.0)


;;;; Global controls

(defcustom neomacs-window-animations-enabled nil
  "Whether window-layout animations run.

When nil, the default, a layout change is instant and the offscreen texture
ring is not kept.  When t, a layout change moves the window boxes on one
spring.  A window that stays keeps an opaque picture clipped by the moving
edges.  A window that opens fades in, and a window that closes fades out.

`neomacs-window-animations-mode' toggles this.  `setq' stores the value but
does not push it to the renderer.  Use the mode command, `setopt', or
Customize.

Animating a layout change requires the frame as it was before the change, so
while this is t every frame is composed through an offscreen ring — two
full-frame textures and one extra blit per frame, whether or not anything is
moving."
  :type 'boolean
  :group 'neomacs-window-animation
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'window-animations :enabled value)
         (when (boundp 'global-minor-modes)
           (if value
               (add-to-list 'global-minor-modes
                            'neomacs-window-animations-mode)
             (setq global-minor-modes
                   (delq 'neomacs-window-animations-mode
                         global-minor-modes))))))

(define-minor-mode neomacs-window-animations-mode
  "Animate window layout changes.

When off, the default, layout changes are instant.  When on, the window
boxes move on one spring.  A window that stays keeps an opaque picture
clipped by the moving edges.  A window that opens fades in, and a window
that closes fades out.

The boolean is `neomacs-window-animations-enabled'."
  :global t
  :init-value nil
  :lighter nil
  :variable neomacs-window-animations-enabled
  (neomacs-effects--set 'window-animations :enabled
                        neomacs-window-animations-enabled))

(defcustom neomacs-window-animations-slowdown 1.0
  "Multiplier on the length of the window-layout spring.

1.0 is normal speed; 20.0 makes a third-of-a-second motion take about seven
seconds.  Clamped to 0.05-20.0.

This exists so the spring can be watched.  It has no duration to lengthen
by hand, and a screenshot cannot sample a motion of about a third of a
second.  It does not change the feel: stiffness and damping do that."
  :type 'number
  :group 'neomacs-window-animation
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'window-animations :slowdown value)))

(defcustom neomacs-window-animations-damping-ratio 1.0
  "How the window-layout spring arrives.

1.0 settles without bouncing.  Lower values overshoot and ring; higher
values settle more slowly.  Clamped to 0.1-10.0 when the motion is built.

`setq' stores the value but does not push it to the renderer.  Use
`setopt' or Customize."
  :type 'number
  :group 'neomacs-window-animation
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'window-animations :damping-ratio value)))

(defcustom neomacs-window-animations-stiffness 800
  "How hard the window-layout spring pulls.

With mass fixed at 1, the angular frequency is the square root of this
value.  800 settles in about a third of a second.  Values below 1 are
treated as 1.

`setq' stores the value but does not push it to the renderer.  Use
`setopt' or Customize."
  :type 'integer
  :group 'neomacs-window-animation
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'window-animations :stiffness value)))

(defcustom neomacs-child-frame-animations-enabled nil
  "Whether child-frame animations run.

When nil, the default, popups appear and vanish instantly.  When t, the four
slots run at their own defaults: open and close on, movement and resize off.

`neomacs-child-frame-animations-mode' toggles this.  `setq' stores the value
but does not push it to the renderer.  Use the mode command, `setopt', or
Customize.

While this is t, a popup's install and dismissal carry an animation state
and a standing scheduler demand, and every frame of a fade redraws the
popup.  Turning one slot off does not reclaim that, because the other slots
still need it."
  :type 'boolean
  :group 'neomacs-child-frame
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'child-frame-animations :enabled value)
         (when (boundp 'global-minor-modes)
           (if value
               (add-to-list 'global-minor-modes
                            'neomacs-child-frame-animations-mode)
             (setq global-minor-modes
                   (delq 'neomacs-child-frame-animations-mode
                         global-minor-modes))))))

(define-minor-mode neomacs-child-frame-animations-mode
  "Animate child-frame popups.

When on, open and close run at their own defaults.  When off, the default,
popups appear and vanish instantly.

The boolean is `neomacs-child-frame-animations-enabled'."
  :global t
  :init-value nil
  :lighter nil
  :variable neomacs-child-frame-animations-enabled
  (neomacs-effects--set 'child-frame-animations :enabled
                        neomacs-child-frame-animations-enabled))

(defcustom neomacs-child-frame-animations-slowdown 1.0
  "Multiplier on the length of every child-frame animation.

1.0 is normal speed.  Clamped to 0.05-20.0, for the same reason
`neomacs-window-animations-slowdown' is: springs have no duration to
lengthen by hand."
  :type 'number
  :group 'neomacs-child-frame
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'child-frame-animations :slowdown value)))

;;;; Cursor

(defvar neomacs--last-cursor-blink-sync)
(declare-function neomacs--cursor-blink-mirror-state "term/neo-win" ())

(defun neomacs--record-cursor-blink-override ()
  "Record the current `blink-cursor-mode' state so non-forced syncs preserve a
direct defcustom override until `blink-cursor-mode' (or `blink-cursor-interval')
next changes."
  (setq neomacs--last-cursor-blink-sync
        (if (fboundp 'neomacs--cursor-blink-mirror-state)
            (neomacs--cursor-blink-mirror-state)
          (cons (and (boundp 'blink-cursor-mode) blink-cursor-mode t)
                (if (boundp 'blink-cursor-interval) blink-cursor-interval 0.5)))))

(defun neomacs--initialize-cursor-blink-custom (symbol value)
  "Initialize cursor-blink custom SYMBOL without recording a spurious override.
When SYMBOL already has a `saved-value' or `theme-value', apply it through
`custom-initialize-reset' so the user's override is recorded and survives
`neomacs--setup-cursor-blink'.  Otherwise bind only the default value so
`neomacs--last-cursor-blink-sync' stays nil and `window-setup-hook' still
mirrors `blink-cursor-mode' (including a pre-setup `(blink-cursor-mode -1)')."
  (if (or (get symbol 'saved-value)
          (get symbol 'theme-value))
      (custom-initialize-reset symbol value)
    (custom-initialize-default symbol value)))

(defcustom neomacs-cursor-blink-enabled t
  "Whether the cursor blinks.

Normally you want `blink-cursor-mode' instead: Neomacs mirrors that variable
into the renderer, so this follows it.  Setting this directly overrides the
mirror until `blink-cursor-mode' or `blink-cursor-interval' next changes."
  :type 'boolean
  :group 'neomacs-cursor
  :initialize #'neomacs--initialize-cursor-blink-custom
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs--record-cursor-blink-override)
         (neomacs-effects--set 'cursor-blink :enabled value)))

(defcustom neomacs-cursor-blink-interval 0.5
  "Seconds between cursor blinks.
Mirrors `blink-cursor-interval'; see `neomacs-cursor-blink-enabled'."
  :type 'number
  :group 'neomacs-cursor
  :initialize #'neomacs--initialize-cursor-blink-custom
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs--record-cursor-blink-override)
         (neomacs-effects--set 'cursor-blink :interval value)))

(defcustom neomacs-cursor-follow-glyph nil
  "Whether to draw the graphical cursor using the point glyph's font box.
The default uses ordinary row alignment.  When non-nil, the drawn cursor
follows the baseline and size of raised, lowered and mixed-size text.
This affects drawing independently of cursor motion effects.
Hollow cursors keep row alignment on text with no baseline shift.
A window with an overlay arrow in its text area keeps row alignment.

To enable glyph following in the current buffer, evaluate
  (setq-local neomacs-cursor-follow-glyph t)
To enable it by default in buffers without a local value, evaluate
  (setq-default neomacs-cursor-follow-glyph t)"
  :type 'boolean
  :group 'neomacs-cursor)

(defcustom neomacs-cursor-motion-enabled t
  "Whether the cursor slides between positions instead of jumping.
When nil the cursor is drawn at its new position on the next frame."
  :type 'boolean
  :group 'neomacs-cursor
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'cursor-motion :enabled value)))

(defcustom neomacs-cursor-motion-speed 1.0
  "How fast the cursor travels, as a multiplier.
Higher is faster.  Interacts with `neomacs-cursor-motion-style': a style with
its own duration uses `neomacs-cursor-motion-duration' instead."
  :type 'number
  :group 'neomacs-cursor
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'cursor-motion :speed value)))

(defcustom neomacs-cursor-motion-style 'neovide
  "The curve the cursor follows between positions.

`neovide' uses per-corner exponential easing, distance-adjusted timing,
and `neomacs-cursor-motion-trail-size', matching Neovide's cursor motion.
`exponential' eases toward the target without a fixed arrival time.
`critically-damped-spring' arrives as fast as possible without overshooting.
The remaining choices are fixed-duration curves and use
`neomacs-cursor-motion-duration'."
  :type '(choice (const neovide)
                 (const exponential)
                 (const critically-damped-spring)
                 (const linear)
                 (const ease-out-quad)
                 (const ease-out-cubic)
                 (const ease-out-expo)
                 (const ease-in-out-cubic))
  :group 'neomacs-cursor
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'cursor-motion :style value)))

(defcustom neomacs-cursor-motion-duration 0.06
  "Seconds the cursor takes to reach its new position.
For `neovide', this is the base duration, scaled by travel distance and
corner alignment.  For `critically-damped-spring', it sets spring timing.
Used directly by fixed-duration styles; ignored by `exponential'."
  :type 'number
  :group 'neomacs-cursor
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'cursor-motion :duration value)))

(defcustom neomacs-cursor-motion-trail-size 0.7
  "How much of a trail the moving cursor leaves, from 0.0 to 1.0.
Zero draws no trail."
  :type 'number
  :group 'neomacs-cursor
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'cursor-motion :trail-size value)))

(defcustom neomacs-cursor-motion-distance-length-adjust t
  "Whether longer cursor jumps take longer in the `neovide' motion style.
Scale the base duration by the logarithm of the travel distance."
  :type 'boolean
  :group 'neomacs-cursor
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'cursor-motion :distance-length-adjust value)))

(defcustom neomacs-cursor-size-transition-enabled nil
  "Whether the cursor animates when it changes shape or size.
This is the change from a box to a bar when entering `overwrite-mode', or
between characters of different widths."
  :type 'boolean
  :group 'neomacs-cursor
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'cursor-size-transition :enabled value)))

(defcustom neomacs-cursor-size-transition-duration 0.1
  "Seconds a cursor size or shape change takes."
  :type 'number
  :group 'neomacs-cursor
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'cursor-size-transition :duration value)))

;;;; Content transitions

(defcustom neomacs-buffer-transition-enabled nil
  "Whether switching the buffer shown in a window is animated.

When nil, the default, the new buffer is drawn on the next frame.  When t,
the switch uses `neomacs-buffer-transition-effect'.

`neomacs-buffer-transition-mode' toggles this.  `setq' stores the value but
does not push it to the renderer.  Use the mode command, `setopt', or
Customize."
  :type 'boolean
  :group 'neomacs-transitions
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'buffer-transition :enabled value)
         (when (boundp 'global-minor-modes)
           (if value
               (add-to-list 'global-minor-modes
                            'neomacs-buffer-transition-mode)
             (setq global-minor-modes
                   (delq 'neomacs-buffer-transition-mode
                         global-minor-modes))))))

(define-minor-mode neomacs-buffer-transition-mode
  "Animate switching the buffer shown in a window.

When off, the default, the switch is instant.  When on, a switch uses
`neomacs-buffer-transition-effect'.  `page-curl', the default effect, peels
the outgoing buffer from a corner and the incoming buffer is already
underneath.

The boolean is `neomacs-buffer-transition-enabled'."
  :global t
  :init-value nil
  :lighter nil
  :variable neomacs-buffer-transition-enabled
  (neomacs-effects--set 'buffer-transition :enabled
                        neomacs-buffer-transition-enabled))

(defcustom neomacs-buffer-transition-duration 0.2
  "Seconds a buffer switch takes."
  :type 'number
  :group 'neomacs-transitions
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'buffer-transition :duration value)))

(defcustom neomacs-buffer-transition-effect 'page-curl
  "How the outgoing buffer gives way to the incoming one.

`page-curl', the default, peels the outgoing buffer from a corner.
With `auto' and `forward', that carries the bottom-right corner off
to the left.  `slide' moves one buffer across the other.  The
remainder are decorative."
  :type '(choice (const crossfade) (const slide) (const scale-zoom)
                 (const fade-edges) (const cascade) (const parallax)
                 (const tilt) (const page-curl) (const card-flip)
                 (const cylinder-roll) (const wobbly) (const wave)
                 (const per-line-spring) (const liquid) (const motion-blur)
                 (const chromatic-aberration) (const ghost-trails)
                 (const color-temperature) (const crt-scanlines)
                 (const depth-of-field) (const typewriter-reveal))
  :group 'neomacs-transitions
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'buffer-transition :effect value)))

(defcustom neomacs-buffer-transition-easing 'ease-out-quad
  "Curve shape for a buffer switch."
  :type '(choice (const linear) (const ease-out-quad) (const ease-out-cubic)
                 (const ease-out-expo) (const ease-in-out-cubic)
                 (const spring) (const cubic-bezier))
  :group 'neomacs-transitions
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'buffer-transition :easing value)))

(defcustom neomacs-buffer-transition-axis 'auto
  "Which way a directional buffer transition moves.

`auto' is horizontal for a buffer switch.  With `page-curl' and `forward',
that peels the bottom-right corner off to the left."
  :type '(choice (const auto) (const horizontal) (const vertical))
  :group 'neomacs-transitions
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'buffer-transition :axis value)))

(defcustom neomacs-buffer-transition-direction 'forward
  "Which sense a directional buffer transition runs in.

`forward' is the default.  With `page-curl' and a horizontal axis, that
peels the bottom-right corner off to the left, and `backward' peels the
bottom-left corner the other way.  A vertical axis peels the right corner
of the top or bottom edge.  Other effects use the same sense and do not
peel.  Used when the switch itself does not imply a direction."
  :type '(choice (const forward) (const backward))
  :group 'neomacs-transitions
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'buffer-transition :direction value)))

(defcustom neomacs-scroll-transition-enabled nil
  "Whether scrolling a window is animated.
When nil the viewport jumps to its new position on the next frame."
  :type 'boolean
  :group 'neomacs-transitions
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'scroll-transition :enabled value)))

(defcustom neomacs-scroll-transition-duration 0.15
  "Seconds a scroll takes."
  :type 'number
  :group 'neomacs-transitions
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'scroll-transition :duration value)))

(defcustom neomacs-scroll-transition-effect 'slide
  "How the viewport moves when scrolling."
  :type '(choice (const slide) (const crossfade) (const scale-zoom)
                 (const fade-edges) (const cascade) (const parallax)
                 (const tilt) (const page-curl) (const card-flip)
                 (const cylinder-roll) (const wobbly) (const wave)
                 (const per-line-spring) (const liquid) (const motion-blur)
                 (const chromatic-aberration) (const ghost-trails)
                 (const color-temperature) (const crt-scanlines)
                 (const depth-of-field) (const typewriter-reveal))
  :group 'neomacs-transitions
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'scroll-transition :effect value)))

(defcustom neomacs-scroll-transition-easing 'ease-out-quad
  "Curve shape for a scroll."
  :type '(choice (const linear) (const ease-out-quad) (const ease-out-cubic)
                 (const ease-out-expo) (const ease-in-out-cubic)
                 (const spring) (const cubic-bezier))
  :group 'neomacs-transitions
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'scroll-transition :easing value)))


;;;; The gallery

;; The ~150 decorative effects are generated rather than written out. One
;; option per effect, holding its properties as a plist, with a `:type' built
;; from the Rust schema so each property still gets a real widget.
;;
;; Per-effect rather than per-property, unlike the behavioural options above,
;; and that difference is deliberate. Nobody completes on
;; `neomacs-effect-argyle-pattern-diamond-size'; what you do with a gallery is
;; browse it, turn one on, and nudge a number. Generating 800 more symbols
;; would bury the 61 above in `M-x customize-apropos', and each would carry a
;; docstring nobody wrote.

(defun neomacs-effects--property-type (entry)
  "Build a customization type for one `neomacs-effect-schema' ENTRY."
  (pcase (cadr entry)
    ('boolean 'boolean)
    ('integer 'integer)
    ('seconds '(number :tag "Seconds"))
    ('unit-interval '(number :tag "0.0 to 1.0"))
    ('percentage '(number :tag "0 to 100"))
    ('color '(choice (string :tag "#RRGGBB")
                     (repeat :tag "Channels" number)))
    ('color-list '(repeat (repeat :tag "Channels" number)))
    ('symbol `(choice ,@(mapcar (lambda (name) (list 'const name))
                                (cddr entry))))
    (_ 'sexp)))

(defun neomacs-effects--plist-type (schema)
  "Build a plist customization type from SCHEMA."
  `(plist :options
          ,(mapcar (lambda (entry)
                     (list (car entry) (neomacs-effects--property-type entry)))
                   schema)))

(defun neomacs-effects--define-gallery ()
  "Define one option per decorative effect, from the Rust schema."
  (dolist (effect (neomacs-effect-names 'shader))
    (let* ((schema (neomacs-effect-schema effect))
           (symbol (intern (format "neomacs-effect-%s" effect))))
      (custom-declare-variable
       symbol
       `',(neomacs-effect-get effect)
       (format "Properties of the `%s' renderer effect.

A plist of the properties this effect accepts; see the widget for the type of
each.  Decorative effects are configured one effect at a time rather than one
property at a time — see the commentary in neomacs-effects.el."
               effect)
       :type (neomacs-effects--plist-type schema)
       :group 'neomacs-effects-gallery
       :set (lambda (symbol value)
              (set-default symbol value)
              (when (and (eq effect 'backdrop-blur)
                         (boundp 'neomacs-backdrop-blur-mode))
                (setq neomacs-backdrop-blur-mode
                      (and (plist-get value :enabled) t)))
              (when (fboundp 'neomacs--effect-set)
                (ignore-errors (apply #'neomacs--effect-set effect value))))))))

(defgroup neomacs-effects-gallery nil
  "Decorative renderer effects.

Roughly a hundred and fifty shader effects — cursor comets, auroras, patterned
backgrounds.  Each is one option holding that effect's properties."
  :group 'neomacs
  :prefix "neomacs-effect-")

;;;; Gaussian / Dual Kawase Backdrop Blur

(defgroup neomacs-backdrop-blur nil
  "GPU Dual Kawase backdrop blur and OS behind-window blur.

In-renderer GPU backdrop blur (`neomacs-backdrop-blur-mode' /
`neomacs-effect-backdrop-blur') runs a Dual Kawase blur pyramid over the live
rendered scene behind child frames, mode-lines, and optional inactive split
windows, with zero GPU cost when disabled.

OS behind-window blur (`neomacs-window-backdrop-blur-mode') asks the native
compositor (macOS WindowServer, Windows 11 DWM Acrylic/Mica, Linux X11
KWin/picom, or Wayland `ext-background-effect-v1' / `org_kde_kwin_blur_manager'
/ compositor rules) to blur desktop content behind translucent frames when
`alpha-background' is below 100."
  :group 'neomacs
  :prefix "neomacs-")

(define-minor-mode neomacs-backdrop-blur-mode
  "Toggle GPU Dual Kawase backdrop blur for child frames and mode-lines.

Individual frames can override the global setting via frame parameters:
- `backdrop-blur': nil (inherit), t / `auto' (enable), `disabled' / `none' / 0
  (disable), a positive number in (0, 128] (enable with radius), or an OS material
  symbol (`acrylic', `mica', `tabbed', `hud', `popover', `sidebar', `under-window').
- `backdrop-blur-radius': nil (inherit) or a number in 0..128 (0 disables)."
  :global t
  :init-value nil
  :group 'neomacs-backdrop-blur
  (let ((enabled (and neomacs-backdrop-blur-mode t)))
    (neomacs-effects--set 'backdrop-blur :enabled enabled)
    (when (boundp 'neomacs-effect-backdrop-blur)
      (set-default 'neomacs-effect-backdrop-blur
                   (plist-put (copy-sequence (default-value 'neomacs-effect-backdrop-blur))
                              :enabled enabled)))))

(defcustom neomacs-window-backdrop-blur-enabled nil
  "When non-nil, request OS behind-window blur for translucent top-level frames.
Pair with a frame `alpha-background' value below 100.
Individual top-level frames may override this with the `backdrop-blur' and
`backdrop-blur-radius' frame parameters."
  :type 'boolean
  :group 'neomacs-backdrop-blur
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'window-backdrop-blur :enabled (and value t))))

(define-minor-mode neomacs-window-backdrop-blur-mode
  "Toggle native OS behind-window blur for translucent top-level frames.
Individual top-level frames may override the global setting via the
`backdrop-blur' and `backdrop-blur-radius' frame parameters."
  :global t
  :variable neomacs-window-backdrop-blur-enabled
  :group 'neomacs-backdrop-blur
  (neomacs-effects--set 'window-backdrop-blur
                        :enabled (and neomacs-window-backdrop-blur-enabled t)))

(defcustom neomacs-window-backdrop-blur-material 'auto
  "Native OS behind-window blur material preset.
`auto' chooses the platform default (or `neomacs-window-backdrop-blur-radius'
when positive).  `acrylic', `mica', and `tabbed' map to Windows 11 DWM
backdrops; `hud', `popover', `sidebar', and `under-window' tune macOS blur."
  :type '(choice (const disabled) (const auto) (const acrylic)
                 (const mica) (const tabbed) (const hud)
                 (const popover) (const sidebar) (const under-window))
  :group 'neomacs-backdrop-blur
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'window-backdrop-blur :material value)))

(defcustom neomacs-window-backdrop-blur-radius 0
  "Explicit behind-window OS blur radius in points (0 = platform default, 1..100).
Used when `neomacs-window-backdrop-blur-material' is `auto'."
  :type 'integer
  :group 'neomacs-backdrop-blur
  :set (lambda (symbol value)
         (set-default symbol value)
         (neomacs-effects--set 'window-backdrop-blur :radius value)))

;;;; Keeping the options honest

(defconst neomacs-effects--behavioral-effects
  '(window-animations cursor-blink
    cursor-motion cursor-size-transition
    buffer-transition scroll-transition
    child-frame-open child-frame-close
    child-frame-movement child-frame-resize
    child-frame-animations
    window-backdrop-blur)
  "Behavioural effect namespaces whose options follow `neomacs-EFFECT-PROPERTY'.

Window layout is the spring on `window-animations'.  It is not four slots.")

(defun neomacs-effects--value-equal (a b)
  "Compare two effect property values A and B.
Treats numerically equal values and f32/f64 widening equivalents (such as
Lisp `0.7' vs Rust `0.7f32') as equal so stock defaults emit no spurious sync."
  (cond
   ((and (numberp a) (numberp b))
    (or (= a b)
        (and (or (floatp a) (floatp b))
             (<= (abs (- a b))
                 (* 1e-6 (max 1.0 (abs a) (abs b)))))))
   ((and (consp a) (consp b))
    (and (neomacs-effects--value-equal (car a) (car b))
         (neomacs-effects--value-equal (cdr a) (cdr b))))
   (t (equal a b))))

(defun neomacs-effects--plist-delta (desired current)
  "Return a plist of keys from DESIRED whose values differ from CURRENT."
  (let ((tail desired)
        (delta nil))
    (while tail
      (let* ((key (car tail))
             (val (cadr tail)))
        (unless (and (plist-member current key)
                     (neomacs-effects--value-equal val (plist-get current key)))
          (setq delta (plist-put delta key val))))
      (setq tail (cddr tail)))
    delta))

(defun neomacs-effects-sync ()
  "Push all Lisp effect options that differ from the renderer's current snapshot.

Called from `window-setup-hook' once the display exists, so any option set
during init (whether via `setopt', Customize, or pre-setup `setq') takes effect
without sending redundant commands when options remain at their stock defaults.
`cursor-blink' is skipped here because `neomacs--setup-cursor-blink' owns its
mirroring with `blink-cursor-mode'."
  (when (fboundp 'neomacs--effect-set)
    (let ((has-get (fboundp 'neomacs-effect-get)))
      (when (boundp 'neomacs-visual-effects-mode)
        (let* ((desired (and (default-value 'neomacs-visual-effects-mode) t))
               (visual-cur (and has-get
                                (ignore-errors
                                  (neomacs-effect-get 'visual-effects)))))
          (unless (and has-get
                       (plist-member visual-cur :enabled)
                       (eq desired (and (plist-get visual-cur :enabled) t)))
            (neomacs-effects--set 'visual-effects :enabled desired))))
      (when (fboundp 'neomacs-effect-schema)
        (dolist (effect neomacs-effects--behavioral-effects)
          (unless (eq effect 'cursor-blink)
            (let ((current (and has-get
                                (ignore-errors (neomacs-effect-get effect))))
                  (delta nil))
              (dolist (entry (ignore-errors (neomacs-effect-schema effect)))
                (let* ((key (car entry))
                       (property (substring (symbol-name key) 1))
                       (symbol (intern (format "neomacs-%s-%s" effect property))))
                  (when (boundp symbol)
                    (let ((desired (default-value symbol)))
                      (unless (and has-get
                                   (plist-member current key)
                                   (neomacs-effects--value-equal
                                    desired (plist-get current key)))
                        (setq delta (plist-put delta key desired)))))))
              (when delta
                (ignore-errors (apply #'neomacs--effect-set effect delta)))))))
      (when (fboundp 'neomacs-effect-names)
        (dolist (effect (ignore-errors (neomacs-effect-names 'shader)))
          (let ((symbol (intern (format "neomacs-effect-%s" effect))))
            (when (boundp symbol)
              (let* ((desired (default-value symbol))
                     (current (and has-get
                                   (ignore-errors (neomacs-effect-get effect))))
                     (delta (if has-get
                                (neomacs-effects--plist-delta desired current)
                              desired)))
                (when delta
                  (ignore-errors
                    (apply #'neomacs--effect-set effect delta)))))))))))

(defun neomacs-effects--check-schema ()
  "Warn if the options above no longer match what the renderer accepts.

The behavioural options are written by hand, so a property renamed or removed
in Rust would leave an option that silently does nothing.  This compares the
two and reports the difference rather than letting it rot."
  (dolist (effect neomacs-effects--behavioral-effects)
    (dolist (entry (neomacs-effect-schema effect))
      (let* ((property (substring (symbol-name (car entry)) 1))
             (symbol (intern (format "neomacs-%s-%s" effect property))))
        (unless (boundp symbol)
          (display-warning
           'neomacs
           (format "%s accepts :%s but there is no `%s' to set it"
                   effect property symbol)
           :warning))))))

(when (fboundp 'neomacs-effect-schema)
  (neomacs-effects--define-gallery)
  (neomacs-effects--check-schema))

(provide 'neomacs-effects)

;;; neomacs-effects.el ends here
