use neovm_core::emacs_core::print::{LispPrinted, print_value};
use neovm_core::emacs_core::Value;

fn format_value_with_display(value: &Value) -> String {
    format!("{value}")
}

fn format_printed_with_display(printed: &LispPrinted) -> String {
    format!("{printed}")
}

fn format_printed_with_debug(printed: &LispPrinted) -> String {
    format!("{printed:?}")
}

fn format_printed_with_to_string(value: &Value) -> String {
    print_value(value).to_string()
}

fn main() {
    let value = Value::NIL;
    let printed = print_value(&value);
    let _ = format_value_with_display(&value);
    let _ = format_printed_with_display(&printed);
    let _ = format_printed_with_debug(&printed);
    let _ = format_printed_with_to_string(&value);
}
