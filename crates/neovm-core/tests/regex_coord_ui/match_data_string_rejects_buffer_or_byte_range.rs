use neovm_text::emacs_core::regex::{
    LispCharMatchRange, LispMatchPosition, MatchData, SliceByteRange,
};

fn main() {
    let buffer_range = LispCharMatchRange::new(
        LispMatchPosition::new(1),
        LispMatchPosition::new(4),
    );
    let _ = MatchData::string(vec![Some(buffer_range)], None);

    let slice_range = SliceByteRange::new(0, 3);
    let _ = MatchData::string(vec![Some(slice_range)], None);
}
