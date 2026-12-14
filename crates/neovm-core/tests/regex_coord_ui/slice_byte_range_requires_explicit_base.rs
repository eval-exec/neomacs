use neovm_edit::buffer::EmacsByteRange;
use neovm_text::emacs_core::regex::SliceByteRange;

fn takes_buffer_bytes(_range: EmacsByteRange) {}

fn main() {
    let haystack_relative = SliceByteRange::new(2, 5);
    takes_buffer_bytes(haystack_relative);
}
