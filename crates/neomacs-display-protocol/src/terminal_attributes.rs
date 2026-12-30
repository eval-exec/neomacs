//! What a terminal frame writes for one realized face.
//!
//! Single canonical conversion matching GNU Emacs 31.1 `realize_tty_face`
//! (`src/xfaces.c:6702-6822`) and `turn_on_face` (`src/term.c:2046-2128`).
//! Shared by TTY popup menus, the TTY menu bar, and ordinary TTY buffer text.

use crate::terminal_color::TerminalColor;

/// GNU's `FONT_WEIGHT_NAME_NUMERIC` value for `medium` (`src/font.c`).
/// `realize_tty_face` (`src/xfaces.c:6723`) sets `tty_bold_p` iff `weight > 100`
/// (starting at `semi-bold` = 180).
pub const GNU_TTY_NORMAL_WEIGHT: u16 = 100;

/// GNU's `FONT_SLANT_NAME_NUMERIC` value for `normal` (`src/font.c`).
/// `realize_tty_face` (`src/xfaces.c:6725`) sets `tty_italic_p` iff `slant != 100`
/// (`italic` = 200, `oblique` = 210, `reverse-italic` = 10, `reverse-oblique` = 0).
pub const GNU_TTY_NORMAL_SLANT: u16 = 100;

/// Minimum CSS weight that maps to `FontWeight::SemiBold` (`gnu_numeric() == 180 > 100`).
/// Matches `FontWeight::from_css_weight` where `451..=550` is `Medium` (100) and
/// `551..=650` is `SemiBold` (180).
pub const CSS_TTY_BOLD_MIN_WEIGHT: u16 = 551;

/// One color channel (`foreground` or `background`) of a terminal face before
/// GNU `realize_tty_face` / `turn_on_face` resolves inverse video and standout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TerminalPixel {
    /// GNU `FACE_TTY_DEFAULT_FG_COLOR`.
    DefaultForeground,
    /// GNU `FACE_TTY_DEFAULT_BG_COLOR`.
    DefaultBackground,
    /// Concrete `tty-color-desc` terminal color index or 24-bit direct color.
    Color(TerminalColor),
}

impl TerminalPixel {
    #[inline]
    pub const fn written(self) -> Option<TerminalColor> {
        match self {
            Self::Color(color) => Some(color),
            Self::DefaultForeground | Self::DefaultBackground => None,
        }
    }
}

/// Semantic attributes of a realized Emacs face needed to derive GNU's
/// terminal [`CellAttrs`] (`realize_tty_face`, `src/xfaces.c:6702-6822`;
/// `turn_on_face`, `src/term.c:2046-2128`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalFaceInput {
    pub foreground: TerminalPixel,
    pub background: TerminalPixel,
    pub inverse_video: bool,
    /// GNU numeric weight (`FONT_WEIGHT_NAME_NUMERIC`, where `medium` = 100).
    pub weight_gnu_numeric: u16,
    /// GNU numeric slant (`FONT_SLANT_NAME_NUMERIC`, where `normal` = 100).
    pub slant_gnu_numeric: u16,
    /// GNU `enum face_underline_type` code (`0..=5`).
    pub underline: u8,
    pub underline_color: Option<TerminalColor>,
    pub strikethrough: bool,
    /// GNU `tty_suppress_bold_inverse_default_colors_p` (`src/xfaces.c:6815-6819`).
    pub suppress_bold_inverse_default_colors: bool,
}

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
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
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

impl CellAttrs {
    /// Whether a GNU numeric font weight (`FONT_WEIGHT_NAME_NUMERIC`) renders
    /// bold on a TTY (`src/xfaces.c:6723`).
    #[inline]
    pub const fn bold_for_gnu_weight(weight_gnu_numeric: u16) -> bool {
        weight_gnu_numeric > GNU_TTY_NORMAL_WEIGHT
    }

    /// Whether a CSS font weight renders bold on a TTY (matching
    /// `FontWeight::from_css_weight(w).gnu_numeric() > 100`).
    #[inline]
    pub const fn bold_for_css_weight(css_weight: u16) -> bool {
        css_weight >= CSS_TTY_BOLD_MIN_WEIGHT
    }

    /// Whether a GNU numeric font slant (`FONT_SLANT_NAME_NUMERIC`) renders
    /// italic/dim on a TTY (`src/xfaces.c:6725`).
    #[inline]
    pub const fn italic_for_gnu_slant(slant_gnu_numeric: u16) -> bool {
        slant_gnu_numeric != GNU_TTY_NORMAL_SLANT
    }

    /// Derive terminal cell attributes from a realized face using GNU's
    /// `realize_tty_face` (`src/xfaces.c:6702-6822`) and `turn_on_face`
    /// (`src/term.c:2046-2128`) rules.
    pub const fn from_terminal_face(input: TerminalFaceInput) -> Self {
        let (mut foreground, mut background) = if input.inverse_video {
            (input.background, input.foreground)
        } else {
            (input.foreground, input.background)
        };
        let inverse_default_colors = matches!(foreground, TerminalPixel::DefaultBackground)
            && matches!(background, TerminalPixel::DefaultForeground);
        // Only standout can show a default color on the other side, and in
        // standout GNU writes each color to the side it came from
        // (`src/term.c:2055-2059`, `2098-2118`).
        let standout = matches!(foreground, TerminalPixel::DefaultBackground)
            || matches!(background, TerminalPixel::DefaultForeground);
        if standout {
            (foreground, background) = (background, foreground);
        }
        let mut bold = Self::bold_for_gnu_weight(input.weight_gnu_numeric);
        if input.suppress_bold_inverse_default_colors && bold && inverse_default_colors {
            bold = false;
        }
        Self {
            fg: foreground.written(),
            bg: background.written(),
            bold,
            italic: Self::italic_for_gnu_slant(input.slant_gnu_numeric),
            underline: input.underline,
            underline_color: input.underline_color,
            strikethrough: input.strikethrough,
            inverse: standout,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input() -> TerminalFaceInput {
        TerminalFaceInput {
            foreground: TerminalPixel::DefaultForeground,
            background: TerminalPixel::DefaultBackground,
            inverse_video: false,
            weight_gnu_numeric: GNU_TTY_NORMAL_WEIGHT,
            slant_gnu_numeric: GNU_TTY_NORMAL_SLANT,
            underline: 0,
            underline_color: None,
            strikethrough: false,
            suppress_bold_inverse_default_colors: false,
        }
    }

    #[test]
    fn weight_threshold_matches_gnu_above_medium() {
        for (weight, expected) in [
            (0, false),   // thin
            (80, false),  // normal
            (100, false), // medium
            (180, true),  // semi-bold
            (200, true),  // bold
            (210, true),  // black
            (250, true),  // ultra-heavy
        ] {
            let mut input = base_input();
            input.weight_gnu_numeric = weight;
            assert_eq!(
                CellAttrs::from_terminal_face(input).bold,
                expected,
                "weight {weight}"
            );
        }
        assert!(!CellAttrs::bold_for_css_weight(400));
        assert!(!CellAttrs::bold_for_css_weight(500));
        assert!(CellAttrs::bold_for_css_weight(600));
        assert!(CellAttrs::bold_for_css_weight(700));
        assert!(CellAttrs::bold_for_css_weight(900));
    }

    #[test]
    fn slant_matches_gnu_every_non_normal_slant() {
        for (slant, expected) in [
            (0, true),    // reverse-oblique
            (10, true),   // reverse-italic
            (100, false), // normal
            (200, true),  // italic
            (210, true),  // oblique
        ] {
            let mut input = base_input();
            input.slant_gnu_numeric = slant;
            assert_eq!(
                CellAttrs::from_terminal_face(input).italic,
                expected,
                "slant {slant}"
            );
        }
    }

    #[test]
    fn inverse_and_crossed_defaults_match_gnu_standout_rules() {
        let red = TerminalColor::Indexed(1);
        let blue = TerminalColor::Indexed(4);

        // Both concrete + inverse -> swapped without standout.
        let mut both = base_input();
        both.foreground = TerminalPixel::Color(red);
        both.background = TerminalPixel::Color(blue);
        both.inverse_video = true;
        let attrs = CellAttrs::from_terminal_face(both);
        assert_eq!(
            (attrs.fg, attrs.bg, attrs.inverse),
            (Some(blue), Some(red), false)
        );

        // Concrete fg + default bg + inverse -> own fg + standout.
        let mut one_default = base_input();
        one_default.foreground = TerminalPixel::Color(red);
        one_default.inverse_video = true;
        let attrs = CellAttrs::from_terminal_face(one_default);
        assert_eq!((attrs.fg, attrs.bg, attrs.inverse), (Some(red), None, true));

        // Crossed unspecified-bg / unspecified-fg without inverse -> standout.
        let mut crossed = base_input();
        crossed.foreground = TerminalPixel::DefaultBackground;
        crossed.background = TerminalPixel::DefaultForeground;
        let attrs = CellAttrs::from_terminal_face(crossed);
        assert_eq!((attrs.fg, attrs.bg, attrs.inverse), (None, None, true));

        // Suppress bold on inverse default colors.
        let mut suppressed = base_input();
        suppressed.inverse_video = true;
        suppressed.weight_gnu_numeric = 200;
        suppressed.suppress_bold_inverse_default_colors = true;
        let attrs = CellAttrs::from_terminal_face(suppressed);
        assert!(attrs.inverse);
        assert!(!attrs.bold);
    }
}
