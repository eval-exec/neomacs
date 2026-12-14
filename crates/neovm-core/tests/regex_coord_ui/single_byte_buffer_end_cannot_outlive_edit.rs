use neovm_edit::buffer::{Buffer, BufferText, EmacsBytePos};

fn mutate_buffer_text(_text: &mut BufferText) {}
fn mutate_buffer(_buf: &mut Buffer) {}

fn cannot_hold_across_buffer_text_edit(text: &mut BufferText) {
    let witness = text.single_byte_chars_end().unwrap();
    mutate_buffer_text(text);
    let _ = witness.byte_to_char_pos(EmacsBytePos::new(1));
}

fn cannot_hold_across_buffer_edit(buf: &mut Buffer) {
    let witness = buf.text_single_byte_chars_end().unwrap();
    mutate_buffer(buf);
    let _ = witness.byte_to_char_pos(EmacsBytePos::new(1));
}

fn main() {}
