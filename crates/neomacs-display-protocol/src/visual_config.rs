//! Complete user-facing visual configuration snapshot.
//!
//! Shader effects, cursor behavior, and window transitions share one control
//! plane even though the renderer stores and executes them in different
//! subsystems.  Keeping that distinction behind `VisualConfig` gives Elisp a
//! single named, typed, atomic interface without flattening the runtime model.

use crate::child_frame_animation::{
    ChildFrameAnimation, ChildFrameAnimationsConfig, default_child_frame_close,
    default_child_frame_movement, default_child_frame_open, default_child_frame_resize,
};
use crate::window_animation::{
    WindowAnimation, WindowAnimationsConfig, default_window_close, default_window_movement,
    default_window_open, default_window_resize,
};
use crate::{
    CursorAnimStyle, EffectsConfig, TransitionAxisPreference, TransitionDirection,
    TransitionEasing, TransitionEffect,
};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CursorBlinkConfig {
    pub enabled: bool,
    pub interval: Duration,
}

impl Default for CursorBlinkConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: Duration::from_millis(500),
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CursorMotionConfig {
    pub enabled: bool,
    pub speed: f32,
    pub style: CursorAnimStyle,
    pub duration: Duration,
    pub trail_size: f32,
    pub distance_length_adjust: bool,
}

impl Default for CursorMotionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            speed: 1.0,
            style: CursorAnimStyle::Neovide,
            duration: Duration::from_millis(60),
            trail_size: 0.7,
            distance_length_adjust: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CursorSizeTransitionConfig {
    pub enabled: bool,
    pub duration: Duration,
}

impl Default for CursorSizeTransitionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            // Lisp `neomacs-cursor-size-transition-duration' is 0.1 seconds.
            duration: Duration::from_millis(100),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BufferTransitionConfig {
    pub enabled: bool,
    pub duration: Duration,
    pub effect: TransitionEffect,
    pub easing: TransitionEasing,
    /// Preferred orientation for effects that support either axis.
    pub axis: TransitionAxisPreference,
    /// Semantic movement direction for effects that move content. Forward
    /// moves old content left/up and introduces new content from the
    /// right/bottom.
    pub direction: TransitionDirection,
}

impl Default for BufferTransitionConfig {
    fn default() -> Self {
        Self {
            // Off until the user opts in: switching buffers repaints instantly,
            // matching stock Emacs, the same choice ScrollTransitionConfig makes
            // below. Opt in with
            //   (setopt neomacs-buffer-transition-enabled t)
            // The effect matches Lisp `neomacs-buffer-transition-effect'
            // (`crossfade'). These values apply once the option is enabled.
            enabled: false,
            duration: Duration::from_millis(200),
            effect: TransitionEffect::Crossfade,
            easing: TransitionEasing::EaseOutQuad,
            axis: TransitionAxisPreference::Auto,
            direction: TransitionDirection::Forward,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScrollTransitionConfig {
    pub enabled: bool,
    pub duration: Duration,
    pub effect: TransitionEffect,
    pub easing: TransitionEasing,
}

impl Default for ScrollTransitionConfig {
    fn default() -> Self {
        Self {
            // Off until the user opts in: C-v/M-v (and other scrolls) update
            // instantly, matching stock Emacs. Opt in with
            //   (setopt neomacs-scroll-transition-enabled t)
            // The effect, duration and easing below apply once it is enabled.
            enabled: false,
            duration: Duration::from_millis(150),
            effect: TransitionEffect::Slide,
            easing: TransitionEasing::EaseOutQuad,
        }
    }
}

/// Master switch for every Neomacs-only animation and decorative effect.
///
/// `enabled` defaults to true. Turning it off does not erase the other
/// fields: the render policy publishes [`VisualConfig::without_visual_effects`]
/// and keeps this snapshot so the same options apply again when it is turned
/// back on. Cursor blink is GNU behavior and is not part of this switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VisualEffectsConfig {
    pub enabled: bool,
}

impl Default for VisualEffectsConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

crate::effect_schema!(VisualEffectsConfig { enabled: bool });

/// Desired visual configuration owned by the evaluator and published as one
/// snapshot to the render thread.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VisualConfig {
    /// The large shader-effect catalog remains a focused renderer type.  Serde
    /// flattening exposes it beside the behavioral configs in the registry.
    #[serde(flatten)]
    pub effects: EffectsConfig,
    pub cursor_blink: CursorBlinkConfig,
    pub cursor_motion: CursorMotionConfig,
    pub cursor_size_transition: CursorSizeTransitionConfig,
    pub buffer_transition: BufferTransitionConfig,
    pub scroll_transition: ScrollTransitionConfig,
    /// Global controls over every window-animation slot below.
    #[serde(default)]
    pub window_animations: WindowAnimationsConfig,
    /// A window appearing: `split-window` and anything else that adds one.
    #[serde(default = "default_window_open")]
    pub window_open: WindowAnimation,
    /// A window going away: `delete-window`, `delete-other-windows`.
    #[serde(default = "default_window_close")]
    pub window_close: WindowAnimation,
    /// A surviving window whose *size* changes. Drives geometry.
    #[serde(default = "default_window_resize")]
    pub window_resize: WindowAnimation,
    /// A surviving window that only moves. Drives geometry.
    #[serde(default = "default_window_movement")]
    pub window_movement: WindowAnimation,
    /// Global controls over every child-frame-animation slot below.
    #[serde(default)]
    pub child_frame_animations: ChildFrameAnimationsConfig,
    /// A child frame appearing: posframe and Corfu popups fading in.
    #[serde(default = "default_child_frame_open")]
    pub child_frame_open: ChildFrameAnimation,
    /// A child frame going away: `delete-frame` on a child frame.
    #[serde(default = "default_child_frame_close")]
    pub child_frame_close: ChildFrameAnimation,
    /// A child frame whose anchor moved. Drives placement only.
    #[serde(default = "default_child_frame_movement")]
    pub child_frame_movement: ChildFrameAnimation,
    /// A child frame whose size changes. Reserved for content crossfades.
    #[serde(default = "default_child_frame_resize")]
    pub child_frame_resize: ChildFrameAnimation,
    /// Product opt-out for Neomacs-only animation and decoration.
    ///
    /// Missing on older snapshots, which means on: those snapshots were saved
    /// when the switch did not exist and the effects were already running.
    #[serde(default)]
    pub visual_effects: VisualEffectsConfig,
}

/// Written out rather than derived, because the four window-animation slots do
/// not share a default: opening and closing are easings, resizing and moving
/// are springs, and closing ships disabled. Those per-slot values are what a
/// user gets after clearing the master, which itself ships off so that an
/// ordinary configuration has instant layout changes. A `#[derive(Default)]`
/// would give all four the same value and silently ignore the
/// `#[serde(default = ...)]` attributes above, which only apply to
/// deserialization.
impl Default for VisualConfig {
    fn default() -> Self {
        Self {
            effects: EffectsConfig::default(),
            cursor_blink: CursorBlinkConfig::default(),
            cursor_motion: CursorMotionConfig::default(),
            cursor_size_transition: CursorSizeTransitionConfig::default(),
            buffer_transition: BufferTransitionConfig::default(),
            scroll_transition: ScrollTransitionConfig::default(),
            window_animations: WindowAnimationsConfig::default(),
            window_open: default_window_open(),
            window_close: default_window_close(),
            window_resize: default_window_resize(),
            window_movement: default_window_movement(),
            child_frame_animations: ChildFrameAnimationsConfig::default(),
            child_frame_open: default_child_frame_open(),
            child_frame_close: default_child_frame_close(),
            child_frame_movement: default_child_frame_movement(),
            child_frame_resize: default_child_frame_resize(),
            visual_effects: VisualEffectsConfig::default(),
        }
    }
}

// The behavioural slots publish their schema too. Hand-written rather than
// macro-declared because their defaults differ per instance, but a widget needs
// the same description of them either way.
crate::effect_schema!(CursorBlinkConfig {
    enabled: bool,
    interval: Duration
});
crate::effect_schema!(CursorMotionConfig {
    enabled: bool,
    speed: f32,
    style: CursorAnimStyle,
    duration: Duration,
    trail_size: f32,
    distance_length_adjust: bool,
});
crate::effect_schema!(CursorSizeTransitionConfig {
    enabled: bool,
    duration: Duration
});
crate::effect_schema!(BufferTransitionConfig {
    enabled: bool,
    duration: Duration,
    effect: TransitionEffect,
    easing: TransitionEasing,
    axis: TransitionAxisPreference,
    direction: TransitionDirection,
});
crate::effect_schema!(ScrollTransitionConfig {
    enabled: bool,
    duration: Duration,
    effect: TransitionEffect,
    easing: TransitionEasing,
});

impl VisualConfig {
    pub(crate) fn registered_effect_names() -> Vec<String> {
        let mut names = EffectsConfig::registered_effect_names();
        names.extend([
            "visual-effects".to_owned(),
            "cursor-blink".to_owned(),
            "cursor-motion".to_owned(),
            "cursor-size-transition".to_owned(),
            "buffer-transition".to_owned(),
            "scroll-transition".to_owned(),
            "window-animations".to_owned(),
            "window-open".to_owned(),
            "window-close".to_owned(),
            "window-resize".to_owned(),
            "window-movement".to_owned(),
            "child-frame-animations".to_owned(),
            "child-frame-open".to_owned(),
            "child-frame-close".to_owned(),
            "child-frame-movement".to_owned(),
            "child-frame-resize".to_owned(),
        ]);
        names
    }

    pub(crate) fn apply_effect_operation_in_place(
        &mut self,
        operation: &crate::effect_command::EffectOperation,
    ) -> Result<(), crate::effect_command::EffectConfigError> {
        use crate::effect_command::{EffectOperation, apply_record_properties, rust_name};
        match operation {
            EffectOperation::Set { effect, properties } => {
                let effect_key = rust_name(effect.as_str());
                match effect_key.as_str() {
                    "visual_effects" => apply_record_properties(
                        &mut self.visual_effects,
                        effect.as_str(),
                        properties,
                    ),
                    "cursor_blink" => {
                        apply_record_properties(&mut self.cursor_blink, effect.as_str(), properties)
                    }
                    "cursor_motion" => apply_record_properties(
                        &mut self.cursor_motion,
                        effect.as_str(),
                        properties,
                    ),
                    "cursor_size_transition" => apply_record_properties(
                        &mut self.cursor_size_transition,
                        effect.as_str(),
                        properties,
                    ),
                    "buffer_transition" => apply_record_properties(
                        &mut self.buffer_transition,
                        effect.as_str(),
                        properties,
                    ),
                    "scroll_transition" => apply_record_properties(
                        &mut self.scroll_transition,
                        effect.as_str(),
                        properties,
                    ),
                    "window_animations" => apply_record_properties(
                        &mut self.window_animations,
                        effect.as_str(),
                        properties,
                    ),
                    "window_open" => {
                        apply_record_properties(&mut self.window_open, effect.as_str(), properties)
                    }
                    "window_close" => {
                        apply_record_properties(&mut self.window_close, effect.as_str(), properties)
                    }
                    "window_resize" => apply_record_properties(
                        &mut self.window_resize,
                        effect.as_str(),
                        properties,
                    ),
                    "window_movement" => apply_record_properties(
                        &mut self.window_movement,
                        effect.as_str(),
                        properties,
                    ),
                    "child_frame_animations" => apply_record_properties(
                        &mut self.child_frame_animations,
                        effect.as_str(),
                        properties,
                    ),
                    "child_frame_open" => apply_record_properties(
                        &mut self.child_frame_open,
                        effect.as_str(),
                        properties,
                    ),
                    "child_frame_close" => apply_record_properties(
                        &mut self.child_frame_close,
                        effect.as_str(),
                        properties,
                    ),
                    "child_frame_movement" => apply_record_properties(
                        &mut self.child_frame_movement,
                        effect.as_str(),
                        properties,
                    ),
                    "child_frame_resize" => apply_record_properties(
                        &mut self.child_frame_resize,
                        effect.as_str(),
                        properties,
                    ),
                    _ => self.effects.apply_effect_operation_in_place(operation),
                }
            }
            EffectOperation::Reset { effect } => {
                let effect_key = rust_name(effect.as_str());
                match effect_key.as_str() {
                    "visual_effects" => {
                        self.visual_effects = VisualEffectsConfig::default();
                        Ok(())
                    }
                    "cursor_blink" => {
                        self.cursor_blink = CursorBlinkConfig::default();
                        Ok(())
                    }
                    "cursor_motion" => {
                        self.cursor_motion = CursorMotionConfig::default();
                        Ok(())
                    }
                    "cursor_size_transition" => {
                        self.cursor_size_transition = CursorSizeTransitionConfig::default();
                        Ok(())
                    }
                    "buffer_transition" => {
                        self.buffer_transition = BufferTransitionConfig::default();
                        Ok(())
                    }
                    "scroll_transition" => {
                        self.scroll_transition = ScrollTransitionConfig::default();
                        Ok(())
                    }
                    "window_animations" => {
                        self.window_animations = WindowAnimationsConfig::default();
                        Ok(())
                    }
                    "window_open" => {
                        self.window_open = default_window_open();
                        Ok(())
                    }
                    "window_close" => {
                        self.window_close = default_window_close();
                        Ok(())
                    }
                    "window_resize" => {
                        self.window_resize = default_window_resize();
                        Ok(())
                    }
                    "window_movement" => {
                        self.window_movement = default_window_movement();
                        Ok(())
                    }
                    "child_frame_animations" => {
                        self.child_frame_animations = ChildFrameAnimationsConfig::default();
                        Ok(())
                    }
                    "child_frame_open" => {
                        self.child_frame_open = default_child_frame_open();
                        Ok(())
                    }
                    "child_frame_close" => {
                        self.child_frame_close = default_child_frame_close();
                        Ok(())
                    }
                    "child_frame_movement" => {
                        self.child_frame_movement = default_child_frame_movement();
                        Ok(())
                    }
                    "child_frame_resize" => {
                        self.child_frame_resize = default_child_frame_resize();
                        Ok(())
                    }
                    _ => self.effects.apply_effect_operation_in_place(operation),
                }
            }
        }
    }

    pub(crate) fn effect_values_typed(
        &self,
        effect: &str,
    ) -> Result<
        Vec<(String, crate::effect_command::EffectValue)>,
        crate::effect_command::EffectConfigError,
    > {
        use crate::effect_command::{EffectRecord, rust_name};
        let effect_key = rust_name(effect);
        match effect_key.as_str() {
            "visual_effects" => Ok(self.visual_effects.get_effect_values()),
            "cursor_blink" => Ok(self.cursor_blink.get_effect_values()),
            "cursor_motion" => Ok(self.cursor_motion.get_effect_values()),
            "cursor_size_transition" => Ok(self.cursor_size_transition.get_effect_values()),
            "buffer_transition" => Ok(self.buffer_transition.get_effect_values()),
            "scroll_transition" => Ok(self.scroll_transition.get_effect_values()),
            "window_animations" => Ok(self.window_animations.get_effect_values()),
            "window_open" => Ok(self.window_open.get_effect_values()),
            "window_close" => Ok(self.window_close.get_effect_values()),
            "window_resize" => Ok(self.window_resize.get_effect_values()),
            "window_movement" => Ok(self.window_movement.get_effect_values()),
            "child_frame_animations" => Ok(self.child_frame_animations.get_effect_values()),
            "child_frame_open" => Ok(self.child_frame_open.get_effect_values()),
            "child_frame_close" => Ok(self.child_frame_close.get_effect_values()),
            "child_frame_movement" => Ok(self.child_frame_movement.get_effect_values()),
            "child_frame_resize" => Ok(self.child_frame_resize.get_effect_values()),
            _ => self.effects.effect_values_typed(effect),
        }
    }

    /// Projection used when `visual_effects` is off.
    ///
    /// Cursor blink is left as stored: GNU Emacs blinks too, and
    /// `blink-cursor-mode` owns that. Scroll-bar thickness is left as stored:
    /// it is a width, and GNU paints a scroll bar. Every Neomacs-only
    /// animation slot and decorative catalog entry is forced off. The receiver
    /// is not mutated.
    #[must_use]
    pub fn without_visual_effects(&self) -> Self {
        let mut effective = self.clone();
        effective.visual_effects.enabled = false;
        effective.cursor_motion.enabled = false;
        effective.cursor_size_transition.enabled = false;
        effective.buffer_transition.enabled = false;
        effective.scroll_transition.enabled = false;
        effective.window_animations.off = true;
        effective.child_frame_animations.off = true;
        effective.effects = effective.effects.with_catalog_disabled();
        effective
    }
}
