//! What a terminal frame writes for one realized face.

use crate::terminal_color::TerminalColor;

/// Attributes for a single terminal cell (maps to ANSI SGR sequences).
///
/// The colours are [`TerminalColor`]s, not RGB: GNU's `turn_on_face`
/// (src/term.c:2093-2117) writes the number the realized face already carries
/// and never looks at a colour, because the palette that number came from is
/// `tty-color-alist` -- per-terminal Lisp data that `tty-color-define` can
/// change, which nothing here can re-derive.  `None` is GNU's
/// `FACE_TTY_DEFAULT_FG_COLOR`/`..._BG_COLOR`: a slot
/// `face_tty_specified_color` (src/dispextern.h:1933-1936) rejects, so no
/// colour SGR is emitted for it at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct CellAttrs {
    pub fg: Option<TerminalColor>,
    pub bg: Option<TerminalColor>,
    pub bold: bool,
    pub italic: bool,
    /// GNU's `enum face_underline_type` (src/dispextern.h:1760-1765):
    /// 0=none, 1=single, 2=double-line, 3=wave, 4=dots, 5=dashes.
    pub underline: u8,
    /// The realized underline colour, GNU's `face->underline_color`
    /// (src/dispextern.h:1811), emitted through `TF_set_underline_color`
    /// (src/term.c:2119-2126).
    ///
    /// `None` is GNU's 0, which `turn_on_face` emits nothing for: an underline
    /// with no `:color` of its own, or `(:color foreground-color)`.
    pub underline_color: Option<TerminalColor>,
    pub strikethrough: bool,
    pub inverse: bool,
}
