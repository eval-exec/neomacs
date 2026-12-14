use neovm_edit::buffer::{BufferId, CharPos0, CharRange};
use neovm_text::emacs_core::regex::{MatchData, SliceByteRange};

fn main() {
    let char_range = CharRange::new(CharPos0::new(0), CharPos0::new(3));
    let _ = MatchData::buffer_lisp_chars(vec![Some(char_range)], BufferId(1));

    let slice_range = SliceByteRange::new(0, 3);
    let _ = MatchData::buffer_lisp_chars(vec![Some(slice_range)], BufferId(1));
}
