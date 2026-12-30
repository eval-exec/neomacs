//! The expected directions are what GNU Emacs 31.1 showed for the same text:
//! the side of the window each line stood at, one letter per line. The GUI
//! oracle test `bidi_lines_gui_oracle` runs the forms on both.

use super::*;
use neovm_eval::emacs_core::eval::Context;

struct Shown {
    eval: Context,
    buffer: BufferId,
}

impl Shown {
    fn new(text: &str) -> Self {
        crate::test_utils::init_test_tracing();
        let mut eval = Context::new(crate::test_utils::unit_runtime());
        let buffer = eval.edit.buffers.create_buffer("bidi");
        eval.edit.buffers.set_current(buffer);
        eval.edit
            .buffers
            .insert_into_buffer(buffer, text)
            .expect("insert");
        Self { eval, buffer }
    }

    fn with_regexps(mut self, start: &str, separate: Option<&str>) -> Self {
        let mut set = |name: &str, regexp: &str| {
            self.eval
                .edit
                .buffers
                .set_buffer_local_property(self.buffer, name, Value::string(regexp))
                .expect("buffer variable");
        };
        set("bidi-paragraph-start-re", start);
        if let Some(separate) = separate {
            set("bidi-paragraph-separate-re", separate);
        }
        self
    }

    /// Start of each line, the empty one at the end included.
    fn line_starts(&self) -> Vec<CharPos0> {
        let buffer = self.eval.edit.buffers.get(self.buffer).expect("buffer");
        let end = buffer.total_emacs_byte_end_pos();
        let mut starts = vec![CharPos0::new(0)];
        let mut pos = EmacsBytePos::new(0);
        loop {
            let (next, found) = buffer.nth_newline_emacs_byte(pos, end, 1);
            if found == 0 {
                return starts;
            }
            starts.push(buffer.emacs_byte_pos_to_char_pos_clamped(next));
            pos = next;
        }
    }

    fn walk(&self, origin: CharPos0) -> ParagraphWalk {
        ParagraphWalk::begin(
            &self.eval,
            self.buffer,
            None,
            DisplayTarget::Graphical,
            origin,
        )
    }

    /// The lines from line FIRST on in a window that starts there.
    fn from_line(&self, first: usize) -> String {
        let starts = self.line_starts();
        let mut walk = self.walk(starts[first]);
        starts[first..]
            .iter()
            .map(|start| match walk.direction_at(&self.eval, *start) {
                BaseDirection::LeftToRight => 'L',
                BaseDirection::RightToLeft => 'R',
            })
            .collect()
    }

    fn put_display(&mut self, start: usize, end: usize, spec: Value) {
        let args = [
            Value::fixnum(start as i64),
            Value::fixnum(end as i64),
            Value::symbol("display"),
            spec,
        ];
        self.eval
            .funcall_general(Value::symbol("put-text-property"), args.to_vec())
            .expect("put-text-property");
    }
}

#[test]
fn a_line_has_the_direction_of_its_paragraph() {
    for (text, lines) in [
        ("שלום abc\nghi\n123\nend\n", "RRRRR"),
        ("abc\nשלום\n123\n", "LLLL"),
        ("123\n...\nשלום\nabc\n", "RRRRR"),
        (
            "שלום\nabc\n\n123\n\nabc\nשלום\n\n456\n\nשלום\n",
            "RRRRLLLLLRRR",
        ),
        ("\n\nשלום\nabc\n", "LLLLL"),
        ("שלום\n\n  \n\t\n\nabc\n", "RRRRLLL"),
        ("שלום\n\n", "RRR"),
        ("שלום\nghi", "RR"),
        ("שלום\nabc\n\x0c\nabc\n", "RRRLL"),
        ("שלום\n\x0cabc\nabc\n", "RRRR"),
    ] {
        assert_eq!(Shown::new(text).from_line(0), lines, "{text:?}");
    }
}

#[test]
fn a_window_that_starts_inside_the_text_reads_the_paragraph_above_it() {
    for (text, first, lines) in [
        ("שלום\nghi\njkl\n", 1, "RRR"),
        ("שלום\n\n123\nx\n\n789\n", 1, "LLLLLL"),
        // Nothing here decides, so the paragraph before it does.
        ("שלום\n\n123\n\n789\n", 2, "RRRR"),
    ] {
        assert_eq!(Shown::new(text).from_line(first), lines, "{text:?}");
    }
}

#[test]
fn isolated_text_does_not_decide_and_marks_do() {
    for (text, lines) in [
        ("\u{2067}שלום\u{2069} abc\nghi\n", "LLL"),
        ("\u{2066}abc\u{2069} שלום\nghi\n", "RRR"),
        ("\u{200f}abc\nghi\n", "RRR"),
        ("\u{200e}שלום\nghi\n", "LLL"),
    ] {
        assert_eq!(Shown::new(text).from_line(0), lines, "{text:?}");
    }
}

#[test]
fn a_regexp_can_make_every_line_a_paragraph() {
    let shown = Shown::new("שלום\nghi\n123\nabc\n456\n").with_regexps("^", Some("^"));
    assert_eq!(shown.from_line(0), "RLLLLL");
}

#[test]
fn a_regexp_replaces_the_blank_line() {
    let shown = Shown::new("שלום\nghi\n* 123\n* abc\nשלום\n").with_regexps("^\\*", Some("^$"));
    assert_eq!(shown.from_line(0), "RRRRRL");
}

#[test]
fn a_start_that_is_no_separator_does_not_end_the_paragraph_on_screen() {
    let shown = Shown::new("abc\n* שלום\nghi\n* 12\n").with_regexps("^\\*", None);
    assert_eq!(shown.from_line(0), "LLLLL");
}

#[test]
fn a_regexp_that_does_not_compile_is_the_default_one() {
    let shown = Shown::new("שלום\n\nabc\n").with_regexps("\\(", Some("\\("));
    assert_eq!(shown.from_line(0), "RLLL");
}

#[test]
fn text_under_a_display_property_does_not_decide() {
    let mut shown = Shown::new("abcשלום\nghi\n");
    shown.put_display(1, 4, Value::string("xyz"));
    assert_eq!(shown.from_line(0), "RRR");
}

#[test]
fn the_text_a_display_property_shows_does_not_decide() {
    let mut shown = Shown::new("123abc\nghi\n");
    shown.put_display(1, 4, Value::string("שלום"));
    assert_eq!(shown.from_line(0), "LLL");
}

#[test]
fn a_long_neutral_text_ends_the_search() {
    let mut text = String::from("→");
    text.push_str(&"1".repeat(MAX_STRONG_CHAR_SEARCH + 10));
    text.push_str("שלום\n");
    assert_eq!(Shown::new(&text).from_line(0), "LL");
}

#[test]
fn a_change_is_seen_by_lines_asked_for_in_any_order() {
    let shown = Shown::new("שלום\n\nabc\nx\n");
    let starts = shown.line_starts();
    let mut walk = shown.walk(starts[0]);
    walk.resolve_through(&shown.eval, starts[3]);
    assert!(walk.resolved_direction_at(starts[2]).is_left_to_right());
    assert!(walk.resolved_direction_at(starts[0]).is_right_to_left());
    // Inside a line that is wrapped.
    assert!(
        walk.resolved_direction_at(CharPos0::new(2))
            .is_right_to_left()
    );
}
