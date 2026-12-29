//! The coding system `write-region` encodes with
//! (GNU `choose_write_coding_system`, src/fileio.c).

use super::{buffer_file_is_auto_save_file, native_auto_save_active};
use neovm_eval::emacs_core::builtins::builtin_find_operation_coding_system;
use neovm_eval::emacs_core::eval::Context;
use neovm_text::emacs_core::coding::{
    EolParent, WriteCodingClass, builtin_check_coding_system, classify_write_coding_symbol,
    coding_inherit_eol_type, raw_text_coding_system,
};
use neovm_text::encoding::RuntimeCodingSystem;
use neovm_value::error::{Flow, LispCondition, RetainedLispValue, signal};
use neovm_value::intern::{SymId, WellKnown, intern};
use neovm_value::value::Value;

/// The `write-region` arguments that the choice depends on.
///
/// START and END bound the text after the annotation functions have run.
/// Lisp receives every field in `file-coding-system-alist` functions.
pub(super) struct WriteCodingRequest {
    pub(super) start: Value,
    pub(super) end: Value,
    pub(super) filename: Value,
    pub(super) append: Value,
    pub(super) visit: Value,
    pub(super) lockname: Value,
}

/// A Lisp coding-system value that passed `CHECK_CODING_SYSTEM`.
#[derive(Clone, Copy)]
enum CheckedCoding {
    /// Lisp nil, which GNU reads as `raw-text` when it fixes the end of line.
    Unset,
    Coding(SymId),
}

impl CheckedCoding {
    fn check(eval: &Context, value: Value) -> Result<Self, Flow> {
        if value.is_nil() {
            return Ok(Self::Unset);
        }
        let mode = eval.symbol_mode();
        builtin_check_coding_system(&eval.coding_systems(), &[value], mode)?;
        value
            .as_symbol_id(mode)
            .map(Self::Coding)
            .ok_or_else(|| not_a_symbol(value))
    }

    fn or_raw_text(self) -> SymId {
        match self {
            Self::Unset => intern("raw-text"),
            Self::Coding(coding) => coding,
        }
    }

    /// GNU `coding_inherit_eol_type`.
    fn inherit_eol(self, eval: &Context, parent: EolParent) -> SymId {
        coding_inherit_eol_type(&eval.coding_systems(), self.or_raw_text(), parent)
    }
}

/// Whether the text is written without encoding.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    ByCoding,
    /// GNU `force_raw_text`: a unibyte buffer without a coding system of its
    /// own, or a coding system of type `raw-text`.
    RawText,
}

/// Where the coding system came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// The buffer's own value, or `file-coding-system-alist`.
    BufferOrFileName,
    /// GNU `using_default_coding`: whatever `buffer-file-coding-system` holds
    /// when nothing else decided. It keeps its own end-of-line type.
    BufferDefault,
}

fn not_a_symbol(value: Value) -> Flow {
    signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("symbolp"), value],
    )
}

/// Ask `select-safe-coding-system-function` whether DEFAULT can encode the
/// text. `None` when no such function is defined.
fn confirm_with_selector(
    eval: &mut Context,
    request: &WriteCodingRequest,
    default: impl FnOnce() -> Value,
) -> Result<Option<Value>, Flow> {
    let selector = eval.visible_variable_value_or_nil("select-safe-coding-system-function");
    let symbol = selector
        .as_symbol_id(eval.symbol_mode())
        .ok_or_else(|| not_a_symbol(selector))?;
    if !eval.obarray().fboundp_id(symbol) {
        return Ok(None);
    }
    eval.funcall_general(
        selector,
        vec![
            request.start,
            request.end,
            default(),
            Value::NIL,
            request.filename,
        ],
    )
    .map(Some)
}

/// GNU `choose_write_coding_system`, for the current buffer.
pub(super) fn choose_write_coding_system(
    eval: &mut Context,
    request: &WriteCodingRequest,
) -> Result<RuntimeCodingSystem, Flow> {
    let buffer_id = super::current_buffer_id_or_error(&eval.edit.buffers)?;
    if native_auto_save_active(eval) && !buffer_file_is_auto_save_file(eval, buffer_id) {
        return Ok(RuntimeCodingSystem::from_symbol(intern("utf-8-emacs-unix")));
    }

    let for_write = eval.visible_variable_value_or_nil("coding-system-for-write");
    let chosen = if for_write.is_nil() {
        choose_for_buffer(eval, request)?
    } else {
        let for_write = RetainedLispValue::from(for_write);
        let confirmed = if eval
            .visible_variable_value_or_nil("coding-system-require-warning")
            .is_truthy()
        {
            confirm_with_selector(eval, request, || {
                Value::list(vec![Value::T, for_write.current()])
            })?
        } else {
            None
        };
        CheckedCoding::check(eval, confirmed.unwrap_or_else(|| for_write.current()))?
    };
    Ok(RuntimeCodingSystem::from_symbol(
        chosen.inherit_eol(eval, EolParent::System),
    ))
}

/// The branch without `coding-system-for-write`.
fn choose_for_buffer(
    eval: &mut Context,
    request: &WriteCodingRequest,
) -> Result<CheckedCoding, Flow> {
    // A buffer-local value means that the file was read with some conversion
    // or that the user chose it, so it is used even in a unibyte buffer.
    let own = own_buffer_coding(eval)?;
    let mut encoding = if own.is_nil() && !current_buffer_is_multibyte(eval)? {
        Encoding::RawText
    } else {
        Encoding::ByCoding
    };
    let mut value = own;
    if value.is_nil() {
        let codings = builtin_find_operation_coding_system(
            eval,
            &[
                Value::symbol("write-region"),
                request.start,
                request.end,
                request.filename,
                request.append,
                request.visit,
                request.lockname,
            ],
        )?;
        if codings.is_cons() {
            value = codings.cons_cdr();
        }
    }
    let mut origin = Origin::BufferOrFileName;
    if value.is_nil() {
        value = eval.visible_variable_value_or_nil("buffer-file-coding-system");
        origin = Origin::BufferDefault;
    }

    let mut chosen = CheckedCoding::check(eval, value)?;
    if let CheckedCoding::Coding(coding) = chosen {
        match classify_write_coding_symbol(&eval.coding_systems(), coding) {
            WriteCodingClass::RawText => encoding = Encoding::RawText,
            WriteCodingClass::Selectable => {}
        }
    }
    if encoding == Encoding::ByCoding
        && let Some(selected) = confirm_with_selector(eval, request, || value)?
    {
        chosen = CheckedCoding::check(eval, selected)?;
    }
    if origin == Origin::BufferOrFileName {
        let default = eval
            .buffer_default_value_fixed(&WellKnown::BufferFileCodingSystem)
            .unwrap_or(Value::NIL);
        if let CheckedCoding::Coding(parent) = CheckedCoding::check(eval, default)? {
            chosen = CheckedCoding::Coding(chosen.inherit_eol(eval, EolParent::Coding(parent)));
        }
    }
    if encoding == Encoding::RawText
        && let CheckedCoding::Coding(coding) = chosen
    {
        chosen = CheckedCoding::Coding(raw_text_coding_system(&eval.coding_systems(), coding));
    }
    Ok(chosen)
}

/// `buffer-file-coding-system` when the current buffer has its own value.
fn own_buffer_coding(eval: &Context) -> Result<Value, Flow> {
    let buffer = current_buffer(eval)?;
    Ok(
        if buffer.has_buffer_local_by_sym_id(WellKnown::BufferFileCodingSystem.id()) {
            buffer
                .buffer_local_value("buffer-file-coding-system")
                .unwrap_or(Value::NIL)
        } else {
            Value::NIL
        },
    )
}

fn current_buffer_is_multibyte(eval: &Context) -> Result<bool, Flow> {
    Ok(current_buffer(eval)?.get_multibyte())
}

fn current_buffer(eval: &Context) -> Result<&neovm_edit::buffer::Buffer, Flow> {
    eval.edit
        .buffers
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))
}
