//! Platform-neutral Lisp error construction shared by native adapters.

use super::*;
use std::path::Path;

/// The Lisp name of a file an event reports. Decoding can run Lisp and
/// collect, so callers decode every name before they build the event.
pub(super) fn file_name_to_lisp(
    ctx: &mut crate::emacs_core::eval::Context,
    path: &Path,
) -> Result<neovm_value::heap_types::LispString, Flow> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        crate::emacs_core::eval::data::file_coding::decode_file_name_lisp(
            ctx,
            path.as_os_str().as_bytes(),
        )
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        let bytes = path
            .as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        Ok(neovm_text::encoding::decode_bytes_to_lisp_string(
            &bytes,
            "utf-16le",
            ctx.eol_conversion(),
        ))
    }
}

/// The `file-notify-error` data is `(MESSAGE DETAIL . OBJECTS)`.  DETAIL is an
/// [`ErrorDetail`] and nothing else, so a Rust `Display` string cannot be
/// smuggled into the slot GNU fills from `errno`.
pub(super) fn file_notify_error(
    message: &str,
    detail: Option<ErrorDetail>,
    object: Option<Value>,
) -> Flow {
    let mut tail = match object {
        Some(object) if object.is_cons() => object,
        Some(object) if !object.is_nil() => Value::list(vec![object]),
        _ => Value::NIL,
    };
    if let Some(detail) = detail {
        tail = Value::cons(detail.message().into_system_message_value(), tail);
    }
    let raw_data = Value::cons(Value::string(message), tail);
    neovm_value::error::signal_with_data("file-notify-error", raw_data)
}
