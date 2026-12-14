use neovm_edit::buffer::CharRange;
use neovm_value::value::text_props::{SyntaxPrivatePlists, SyntaxScanPlists};

// Only `TextPropertyTable::syntax_scan_plists` may mint the range proof; a
// downstream scan owner cannot construct one from its own range.
fn forge_private_proof(range: CharRange) -> SyntaxScanPlists<'static> {
    SyntaxScanPlists::Private(SyntaxPrivatePlists {
        range,
        table: std::marker::PhantomData,
    })
}

fn main() {
    let _ = forge_private_proof;
}
