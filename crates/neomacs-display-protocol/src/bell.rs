//! The bell: what a terminal does when Emacs wants the user's attention.

/// Which of its two bells a terminal rings.
///
/// Every GNU `ring_bell_hook` reads the C variable `visible_bell` itself. Here
/// the evaluator reads it once and the terminal is told which bell to ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BellStyle {
    /// A sound.
    Audible,
    /// A flash of the screen. A terminal that cannot flash makes the sound.
    Visible,
}
