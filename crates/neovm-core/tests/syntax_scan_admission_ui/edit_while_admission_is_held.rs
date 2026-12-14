use neovm_edit::buffer::buffer::DirectSyntaxScan;
use neovm_edit::buffer::{Buffer, CharRange};
use neovm_edit::emacs_core::textprop::CharPropertyResolver;

// A held admission keeps `&Buffer` alive for the whole scan; `Buffer::insert`
// (and every other content edit) needs `&mut Buffer`, so this cannot compile.
fn edit_while_admission_is_held<'a>(
    buf: &'a mut Buffer,
    resolver: &'a CharPropertyResolver<'a>,
    range: CharRange,
) {
    let scan: Option<DirectSyntaxScan<'a>> = buf.direct_syntax_scan(resolver, range);
    buf.insert("x");
    let _ = scan;
}

fn main() {}
