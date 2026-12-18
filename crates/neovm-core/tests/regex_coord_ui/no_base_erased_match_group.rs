use neovm_text::emacs_core::regex::{MatchData, MatchGroup};

fn main() {
    // Base-erased MatchGroup must not exist: string and buffer MatchData
    // constructors require distinct typed coordinate ranges.
    let g = MatchGroup::new(1, 2);
    let _ = MatchData::string(vec![Some(g)], None);
}
