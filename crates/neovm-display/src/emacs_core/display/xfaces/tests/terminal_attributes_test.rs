use super::*;
use neovm_value::display_vocab::{FontSlant, FontWeight};

const RED: TerminalColor = TerminalColor::Indexed(1);
const BLUE: TerminalColor = TerminalColor::Indexed(4);

fn face(foreground: Option<TerminalColor>, background: Option<TerminalColor>) -> Face {
    let color = |terminal: TerminalColor| Color::rgb(1, 2, 3).with_terminal(terminal);
    Face {
        foreground: foreground.map(color),
        background: background.map(color),
        ..Face::default()
    }
}

fn paint(face: &Face) -> (Option<TerminalColor>, Option<TerminalColor>, bool) {
    let attrs = terminal_attributes(face);
    (attrs.fg, attrs.bg, attrs.inverse)
}

/// GNU `realize_tty_face` swaps the colors of an inverse face, and
/// `turn_on_face` needs standout only where a default color is involved.
#[test]
fn an_inverse_face_needs_standout_only_for_a_default_color() {
    for (foreground, background, inverse) in [
        (Some(RED), Some(BLUE), (Some(BLUE), Some(RED), false)),
        (Some(RED), None, (Some(RED), None, true)),
        (None, Some(BLUE), (None, Some(BLUE), true)),
        (None, None, (None, None, true)),
    ] {
        let mut face = face(foreground, background);
        assert_eq!(paint(&face), (foreground, background, false));
        face.inverse_video = Some(true);
        assert_eq!(paint(&face), inverse);
    }
}

#[test]
fn frame_colors_on_the_other_side_need_standout() {
    let mut face = face(None, None);
    face.color_specifications.foreground =
        Some(std::sync::Arc::new(SpecifiedColor::FrameBackground));
    face.color_specifications.background =
        Some(std::sync::Arc::new(SpecifiedColor::FrameForeground));
    assert_eq!(paint(&face), (None, None, true));
    face.inverse_video = Some(true);
    assert_eq!(paint(&face), (None, None, false));
}

#[test]
fn weight_and_slant_follow_gnus_numbers() {
    let look = |weight, slant| {
        let attrs = terminal_attributes(&Face {
            weight: Some(weight),
            slant: Some(slant),
            ..Face::default()
        });
        (attrs.bold, attrs.italic)
    };
    assert_eq!(look(FontWeight::Medium, FontSlant::Normal), (false, false));
    assert_eq!(look(FontWeight::SemiBold, FontSlant::Oblique), (true, true));
    assert_eq!(
        look(FontWeight::Light, FontSlant::ReverseItalic),
        (false, true)
    );
}
