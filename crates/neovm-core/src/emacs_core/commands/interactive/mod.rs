//! Interactive command system.
//!
//! Implements:
//! - `InteractiveSpec` and `InteractiveRegistry` for tracking which functions
//!   are interactive commands and their argument specifications.
//! - Built-in functions: `call-interactively`, `interactive-p`,
//!   `called-interactively-p`, `commandp`,
//!   `key-binding`, `local-key-binding`,
//!   `minor-mode-key-binding`, `where-is-internal`,
//!   `describe-key-briefly`, `this-command-keys`,
//!   `this-command-keys-vector`, `thing-at-point`, `bounds-of-thing-at-point`,
//!   `symbol-at-point`.

use crate::emacs_core::error::LispCondition;
use crate::emacs_core::error::{expect_args, expect_max_args, expect_min_args};
use crate::emacs_core::eval::VariableView;
use crate::tagged::SymbolMode;
#[cfg(test)]
use crate::window::DisplayFrameManagerExt;
use std::collections::HashMap;

use super::error::{EvalResult, Flow, FlowKind, FlowResultExt, signal};
use super::eval::Context;
use super::intern::{intern, resolve_sym};
use super::keyboard::pure::{
    KEY_CHAR_ALT, KEY_CHAR_CTRL, KEY_CHAR_HYPER, KEY_CHAR_META, KEY_CHAR_MOD_MASK, KEY_CHAR_SHIFT,
    KEY_CHAR_SUPER, make_event_array_value,
};
use super::keymap::{
    CommandRemappingProbe, DefaultBindingMode, KeymapMarker, OverridingMapPolicy,
    command_remapping_command_name as keymap_command_remapping_command_name,
    command_remapping_lookup_in_keymaps_autoload,
    command_remapping_lookup_in_keymaps_in_obarray as keymap_command_remapping_lookup_in_keymaps_in_obarray,
    command_remapping_normalize_target as keymap_command_remapping_normalize_target,
    current_active_maps_for_position, current_active_maps_for_position_read_only, get_keyelt,
    get_keymap_in_obarray, is_list_keymap, key_binding_apply_remap_in_active_maps,
    keymap_mutation_epoch, keymaps_have_unloaded_autoload_member, list_keymap_for_each_binding,
    lookup_key_in_keymaps_in_obarray_runtime, minor_mode_key_binding_in_context_runtime,
    probe_command_remapping_in_keymaps_in_obarray, resolve_active_key_binding,
    where_is_keymaps_in_context,
};
use super::symbol::Obarray;
use super::value::*;
use crate::buffer::EmacsBytePos;
use crate::emacs_core::SymId;
use crate::emacs_core::intern::WellKnown;

#[cfg(test)]
pub(crate) use crate::emacs_core::eval::interactive_registry::{
    CommandpSymbol, builtin_commandp_interactive,
};

// Interactive command registry/spec substrate moved to the eval manifest (stage-4 W1/E4).
// Core command modules keep the historical paths through this re-export.
pub use crate::emacs_core::eval::interactive_registry::{
    BuiltinInteractiveSpec, InteractiveFormSymbol, InteractiveRegistry, InteractiveSpec,
    WhereIsDefinitionKey, WhereIsKeymapState, WhereIsReverseIndex,
    expect_optional_command_keys_vector, interactive_form_from_spec_value,
    registered_builtin_interactive_form, registered_builtin_interactive_spec,
    registry_interactive_form, sync_interactive_registry_for_symbol_definition,
    validate_call_interactively_args, value_is_interactive_autoload, value_list_to_vec,
};

// `call-interactively` planning data lives in the eval manifest (stage-4
// W1/E4; peer ruling 13:1xZ). Core keeps the acquisition bodies and these
// historical paths for its tests.
pub(crate) use crate::emacs_core::eval::call_interactively::{
    CallInteractivelyArgsSpec, CallInteractivelyCommandIdentity, CallInteractivelyPlan,
    InteractiveInvocationContext, InteractivePrefixFlag, eval_interactive_form_value,
    parse_interactive_code_entries, plan_call_interactively_after_interactive_form_in_state,
};

// ---------------------------------------------------------------------------
// InteractiveSpec — describes how a command reads its arguments
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// InteractiveRegistry — tracks which functions are interactive commands
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Expect helpers (local to this module)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Built-in functions (evaluator-dependent)
// ---------------------------------------------------------------------------

/// `(call-interactively FUNCTION &optional RECORD-FLAG KEYS)`
/// Call FUNCTION interactively, reading arguments according to its
/// interactive spec.
pub(crate) fn builtin_call_interactively(eval: &mut Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    validate_call_interactively_args(&args)?;
    let func_val = args[0];
    // GNU Fcall_interactively snapshots command identity before even asking
    // for the interactive form.  Argument acquisition may recursively read
    // input or run arbitrary Lisp; none of those temporary command values
    // belong to the command that will ultimately be invoked.
    let command_identity = CallInteractivelyCommandIdentity::capture(eval);
    let root_scope = eval.save_specpdl_roots();
    command_identity.push_gc_roots(eval);
    // GNU callint.c obtains the interactive form before deciding whether the
    // function is a command.  This is observable for autoloads: loading and
    // any load error must happen before a possible `commandp` signal.
    let result = (|| {
        let interactive_form = eval.apply(InteractiveFormSymbol::value(), vec![func_val])?;
        let plan = plan_call_interactively_after_interactive_form_in_state(
            &eval.obarray(),
            eval.read_command_keys(),
            &args,
            interactive_form,
            command_identity,
            symbol_mode,
        )?;
        finish_call_interactively_in_eval(eval, plan)
    })();
    eval.restore_specpdl_roots(root_scope);
    result
}

/// `(interactive-p)` -> t if the calling function was called interactively.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_interactive_p(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("interactive-p", &args, 0)?;
    let _ = eval;
    // Emacs 30 keeps `interactive-p` obsolete; it effectively returns nil.
    Ok(Value::NIL)
}

/// `(called-interactively-p &optional KIND)`
/// Return t if the calling function was called interactively.
/// KIND can be 'interactive or 'any.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_called_interactively_p(eval: &mut Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    // Accept 0 or 1 args
    if args.len() > 1 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("called-interactively-p"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    if !eval.interactive().is_called_interactively() {
        return Ok(Value::NIL);
    }

    // GNU Emacs semantics:
    // - KIND = 'interactive => nil
    // - KIND = nil / 'any / unknown => t (when called interactively)
    if args
        .first()
        .is_some_and(|v| v.is_symbol_named("interactive", symbol_mode))
    {
        Ok(Value::NIL)
    } else {
        Ok(Value::T)
    }
}

/// `(command-remapping COMMAND &optional POSITION KEYMAP)` -- return remapped
/// command for COMMAND.
///
/// Respects local/global keymaps when KEYMAP is omitted or nil.
pub(crate) fn builtin_command_remapping(eval: &mut Context, args: &[Value]) -> EvalResult {
    builtin_command_remapping_impl(eval, args)
}

pub(crate) fn builtin_command_remapping_impl(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = ctx.symbol_mode();
    expect_min_args("command-remapping", &args, 1)?;
    expect_max_args("command-remapping", &args, 3)?;
    if let Some(keymap) = args.get(2)
        && !keymap.is_nil()
        && !command_remapping_keymap_arg_valid(keymap, symbol_mode)
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("keymapp"), *keymap],
        ));
    }
    let Some(command_name) = command_remapping_command_name(&args[0], symbol_mode) else {
        return Ok(Value::NIL);
    };
    if let Some(keymap_arg) = args.get(2) {
        match keymap_arg.kind() {
            ValueKind::Cons => {
                let explicit = command_remapping_explicit_keymaps(ctx, keymap_arg);
                return match probe_command_remapping_in_keymaps_in_obarray(
                    &explicit,
                    command_name,
                    Some(ctx.obarray()),
                    symbol_mode,
                ) {
                    CommandRemappingProbe::NeedsAutoload => Ok(
                        command_remapping_lookup_in_keymaps_autoload(ctx, &explicit, command_name)?
                            .unwrap_or(Value::NIL),
                    ),
                    CommandRemappingProbe::Found(target) => {
                        Ok(command_remapping_normalize_target(target, symbol_mode))
                    }
                    CommandRemappingProbe::NotFound => Ok(Value::NIL),
                };
            }
            ValueKind::Nil => {
                let active_maps = current_active_maps_for_position_read_only(
                    ctx,
                    OverridingMapPolicy::Obey,
                    args.get(1),
                )?;
                return match probe_command_remapping_in_keymaps_in_obarray(
                    &active_maps,
                    command_name,
                    Some(ctx.obarray()),
                    symbol_mode,
                ) {
                    CommandRemappingProbe::NeedsAutoload => {
                        Ok(command_remapping_lookup_in_keymaps_autoload(
                            ctx,
                            &active_maps,
                            command_name,
                        )?
                        .unwrap_or(Value::NIL))
                    }
                    CommandRemappingProbe::Found(target) => {
                        Ok(command_remapping_normalize_target(target, symbol_mode))
                    }
                    CommandRemappingProbe::NotFound => Ok(Value::NIL),
                };
            }
            _ => {
                // Not a valid keymap
                return Ok(Value::NIL);
            }
        }
    }
    let active_maps =
        current_active_maps_for_position_read_only(ctx, OverridingMapPolicy::Obey, args.get(1))?;
    match probe_command_remapping_in_keymaps_in_obarray(
        &active_maps,
        command_name,
        Some(ctx.obarray()),
        symbol_mode,
    ) {
        CommandRemappingProbe::NeedsAutoload => {
            Ok(
                command_remapping_lookup_in_keymaps_autoload(ctx, &active_maps, command_name)?
                    .unwrap_or(Value::NIL),
            )
        }
        CommandRemappingProbe::Found(target) => {
            Ok(command_remapping_normalize_target(target, symbol_mode))
        }
        CommandRemappingProbe::NotFound => Ok(Value::NIL),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommandInvocationKind {
    CallInteractively,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    CommandExecute,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumIter)]
enum InteractiveControlLetter {
    FunctionName,
    ExistingBuffer,
    Buffer,
    Character,
    Command,
    Point,
    DirectoryName,
    InvokingEvent,
    ExistingFile,
    File,
    FileWithDirectoryDefault,
    Ignore,
    KeySequence,
    KeySequenceVector,
    UpEvent,
    Mark,
    StringWithInputMethod,
    NumberOrPrefix,
    Number,
    RawPrefix,
    NumericPrefix,
    ActiveRegion,
    Region,
    String,
    Symbol,
    Variable,
    Expression,
    EvalExpression,
    CodingSystemWithPrefix,
    CodingSystem,
}

/// The four GNU interactive file-name readers.
///
/// GNU funnels `D', `f', `F', and `G' through the Lisp-visible
/// `read-file-name' function (`callint.c::read_file_name'), with only these
/// typed policy choices differing between letters.  Keeping the six-argument
/// call shape here prevents the evaluator and VM command paths from silently
/// growing separate native-reader behavior.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InteractiveFileNameKind {
    Directory,
    Existing,
    MayNotExist,
    MayNotExistWithDirectoryDefault,
}

impl InteractiveFileNameKind {
    fn from_control_letter(letter: InteractiveControlLetter) -> Option<Self> {
        match letter {
            InteractiveControlLetter::DirectoryName => Some(Self::Directory),
            InteractiveControlLetter::ExistingFile => Some(Self::Existing),
            InteractiveControlLetter::File => Some(Self::MayNotExist),
            InteractiveControlLetter::FileWithDirectoryDefault => {
                Some(Self::MayNotExistWithDirectoryDefault)
            }
            _ => None,
        }
    }

    /// Call GNU's replaceable Lisp reader with the exact `callint.c'
    /// argument policy for this interactive control letter.
    fn read(self, eval: &mut Context, prompt: Value) -> EvalResult {
        let (default_filename, must_match, initial, predicate) = match self {
            Self::Directory => (
                eval.eval_symbol("default-directory")?,
                Value::symbol("lambda"),
                Value::NIL,
                Value::symbol("file-directory-p"),
            ),
            Self::Existing => (Value::NIL, Value::symbol("lambda"), Value::NIL, Value::NIL),
            Self::MayNotExist => (Value::NIL, Value::NIL, Value::NIL, Value::NIL),
            Self::MayNotExistWithDirectoryDefault => (
                Value::NIL,
                Value::NIL,
                Value::unibyte_string(""),
                Value::NIL,
            ),
        };
        CallintLispFunction::ReadFileName.call(
            eval,
            vec![
                prompt,
                Value::NIL,
                default_filename,
                must_match,
                initial,
                predicate,
            ],
        )
    }
}

/// The Lisp functions GNU `Fcall_interactively` calls by name, through
/// their function cells (`calln (Qname, ...)`, src/callint.c).
///
/// GNU 31 defines every one of them in Lisp, so going through the cell is the
/// behavior: rebinding or advising one changes what an interactive call
/// does, and its own Lisp supplies the keymap, history variable and `eval`
/// binding mode.  Neomacs loads that Lisp unchanged, so its Rust port of
/// callint.c must call these by name and never re-implement them inline.
/// `interactive-form` (callint.c:311) is reached by name where the
/// interactive form is resolved, outside this module.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CallintLispFunction {
    /// `read_file_name` for `D`, `f`, `F` and `G` (callint.c:228-235);
    /// lisp/minibuffer.el.
    ReadFileName,
    /// The `^` prefix (callint.c:414); lisp/simple.el.
    HandleShiftSelection,
    /// `command-history` recording for list and string specs
    /// (callint.c:336, 783); lisp/subr.el.  Called unconditionally, so an
    /// unbound one signals `void-function` as in GNU.
    AddToHistory,
    /// `n`, and `N` without a prefix argument (callint.c:645); lisp/subr.el.
    ReadNumber,
    /// `R` (callint.c:663); lisp/simple.el.
    UseRegionP,
    /// `x` (callint.c:704); lisp/simple.el:1984, `read-from-minibuffer` with
    /// READ=t and `minibuffer-history`.
    ReadMinibuffer,
    /// `X` (callint.c:709); lisp/simple.el:1994, `read--expression` and a
    /// dynamic-binding `eval`.
    EvalMinibuffer,
}

impl CallintLispFunction {
    const fn name(self) -> &'static str {
        match self {
            Self::ReadFileName => "read-file-name",
            Self::HandleShiftSelection => "handle-shift-selection",
            Self::AddToHistory => "add-to-history",
            Self::ReadNumber => "read-number",
            Self::UseRegionP => "use-region-p",
            Self::ReadMinibuffer => "read-minibuffer",
            Self::EvalMinibuffer => "eval-minibuffer",
        }
    }

    /// `calln (Qname, ARGS...)`: call the symbol's current function.
    fn call(self, eval: &mut Context, args: Vec<Value>) -> EvalResult {
        eval.apply(Value::symbol(self.name()), args)
    }
}

/// How a control letter fills GNU's `visargs[i]`, the value that a `%s` in
/// a later prompt formats (`Fformat_message (i - 1, visargs + 1)`,
/// src/callint.c:458-461).
///
/// `Fcall_interactively` fills the slot only with one of these conversions
/// of what the letter just read.  No variant prints its argument.  A letter
/// without a conversion leaves the slot nil, and the callint.c:760-761
/// fallback then shows an argument that is already a string.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InteractiveVisibleArg {
    /// No conversion: `b`, `B`, `d`, `D`, `e`, `f`, `F`, `G`, `i`, `m`,
    /// `M`, `p`, `P`, `r`, `R`, `s`, `U` without a pending up event, `N`
    /// from the prefix argument (callint.c:640-659), and `Z` without one
    /// (callint.c:715-719).
    Unset,
    /// `a`, `C`, `S`: the string object the letter read, before interning
    /// it into the argument (callint.c:466-469, 500-503, 692-694).  It
    /// keeps the read string's own text properties, which an existing
    /// symbol's name need not share.
    ReadString(Value),
    /// `c`: `char-to-string` (callint.c:496).
    CharToString,
    /// `k`, `K`, and `U` with an up event: `key-description`
    /// (callint.c:547, 577, 602).
    KeyDescription,
    /// `n`, and `N` without a prefix argument: `number-to-string`
    /// (callint.c:646).
    NumberToString,
    /// `v`, `x`, `X`, `z`, and `Z` with a prefix argument:
    /// `last_minibuf_string` (callint.c:700-730), the text the last
    /// minibuffer read accepted.
    LastMinibufferString,
}

impl InteractiveVisibleArg {
    /// GNU's `visargs[i]` for ARG, computed when the letter has read it,
    /// as callint.c does.  The conversions signal as their GNU functions
    /// do: an `n` reader that returns a non-number makes `number-to-string`
    /// signal.
    fn visible_value(self, eval: &mut Context, arg: Value) -> EvalResult {
        let converted = match self {
            Self::Unset => Value::NIL,
            Self::ReadString(text) => text,
            Self::CharToString => {
                neovm_eval::emacs_core::builtins::collections::builtin_char_to_string_1(arg)?
            }
            Self::KeyDescription => crate::emacs_core::builtins::keymaps::builtin_key_description(
                &[arg],
                eval.symbol_mode(),
            )?,
            Self::NumberToString => {
                neovm_eval::emacs_core::builtins::strings::builtin_number_to_string_1(eval, arg)?
            }
            Self::LastMinibufferString => eval.last_minibuffer_string(),
        };
        // callint.c:760-761: `if (NILP (visargs[i]) && STRINGP (args[i]))
        // visargs[i] = args[i];`
        Ok(if converted.is_nil() && arg.as_lisp_string().is_some() {
            arg
        } else {
            converted
        })
    }
}

impl InteractiveControlLetter {
    fn from_char(letter: char) -> Option<Self> {
        Some(match letter {
            'a' => Self::FunctionName,
            'b' => Self::ExistingBuffer,
            'B' => Self::Buffer,
            'c' => Self::Character,
            'C' => Self::Command,
            'd' => Self::Point,
            'D' => Self::DirectoryName,
            'e' => Self::InvokingEvent,
            'f' => Self::ExistingFile,
            'F' => Self::File,
            'G' => Self::FileWithDirectoryDefault,
            'i' => Self::Ignore,
            'k' => Self::KeySequence,
            'K' => Self::KeySequenceVector,
            'U' => Self::UpEvent,
            'm' => Self::Mark,
            'M' => Self::StringWithInputMethod,
            'N' => Self::NumberOrPrefix,
            'n' => Self::Number,
            'P' => Self::RawPrefix,
            'p' => Self::NumericPrefix,
            'R' => Self::ActiveRegion,
            'r' => Self::Region,
            's' => Self::String,
            'S' => Self::Symbol,
            'v' => Self::Variable,
            'x' => Self::Expression,
            'X' => Self::EvalExpression,
            'Z' => Self::CodingSystemWithPrefix,
            'z' => Self::CodingSystem,
            _ => return None,
        })
    }

    #[cfg(test)]
    fn letter(self) -> char {
        match self {
            Self::FunctionName => 'a',
            Self::ExistingBuffer => 'b',
            Self::Buffer => 'B',
            Self::Character => 'c',
            Self::Command => 'C',
            Self::Point => 'd',
            Self::DirectoryName => 'D',
            Self::InvokingEvent => 'e',
            Self::ExistingFile => 'f',
            Self::File => 'F',
            Self::FileWithDirectoryDefault => 'G',
            Self::Ignore => 'i',
            Self::KeySequence => 'k',
            Self::KeySequenceVector => 'K',
            Self::UpEvent => 'U',
            Self::Mark => 'm',
            Self::StringWithInputMethod => 'M',
            Self::NumberOrPrefix => 'N',
            Self::Number => 'n',
            Self::RawPrefix => 'P',
            Self::NumericPrefix => 'p',
            Self::ActiveRegion => 'R',
            Self::Region => 'r',
            Self::String => 's',
            Self::Symbol => 'S',
            Self::Variable => 'v',
            Self::Expression => 'x',
            Self::EvalExpression => 'X',
            Self::CodingSystemWithPrefix => 'Z',
            Self::CodingSystem => 'z',
        }
    }

    /// How this letter's arguments are written into `command-history`, one
    /// entry per argument the letter contributes.
    ///
    /// The slice length is the letter's argument count, which is what keeps
    /// this table in step with the arguments the spec walk actually pushes;
    /// `every_letter_reports_one_history_form_per_argument_it_pushes` checks
    /// the two against each other.
    ///
    /// The position-reading letters are GNU's `varies' codes 1-6
    /// (callint.c:151-153, assigned at :510, :631 and :679-681).
    fn history_forms(self) -> &'static [ArgHistoryForm] {
        match self {
            Self::Point => &[ArgHistoryForm::Call("point")],
            Self::Mark => &[ArgHistoryForm::Call("mark")],
            Self::Region => &[
                ArgHistoryForm::Call("region-beginning"),
                ArgHistoryForm::Call("region-end"),
            ],
            Self::ActiveRegion => &[
                ArgHistoryForm::Call("use-region-beginning"),
                ArgHistoryForm::Call("use-region-end"),
            ],
            _ => &[ArgHistoryForm::ByValue],
        }
    }
}

/// How one interactive argument is written into `command-history`.
///
/// GNU keeps this in the `varies' array of `Fcall_interactively'
/// (callint.c:447): an argument that came from point, the mark or the region
/// is recorded as a call to the function that produced it, so replaying the
/// entry through `repeat-complex-command' re-reads the *current* position
/// rather than the one that happened to be current when the command ran.
/// Every other argument is recorded by value.
///
/// Which form an argument takes is fixed by the spec letter that produced it,
/// never by the value it produced -- `R' records the `use-region-*' calls even
/// when the region was inactive and both arguments came out nil.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ArgHistoryForm {
    ByValue,
    Call(&'static str),
}

impl ArgHistoryForm {
    /// GNU's `visargs[i]` assignment (callint.c:780-782).
    fn record(self, value: Value, symbol_mode: SymbolMode) -> Value {
        match self {
            Self::ByValue => quotify_history_arg(value, symbol_mode),
            Self::Call(function) => Value::list(vec![Value::symbol(function)]),
        }
    }
}

/// GNU's `quotify_arg` (callint.c:127): wrap the argument in `quote` unless it
/// already evaluates to itself.  Conses and symbols other than nil and t need
/// the quote; numbers, strings, vectors and the two self-evaluating symbols do
/// not.
fn quotify_history_arg(value: Value, symbol_mode: SymbolMode) -> Value {
    let needs_quote = value.is_cons()
        || (value.as_symbol_id(symbol_mode).is_some()
            && !value.is_nil()
            && !eq_value_swp(&value, &Value::T, symbol_mode == SymbolMode::Positioned));
    if needs_quote {
        Value::list(vec![Value::symbol("quote"), value])
    } else {
        value
    }
}

fn interactive_event_symbol_name(event: &Value, symbol_mode: SymbolMode) -> Option<&'static str> {
    match symbol_mode.unwrap(*event).kind() {
        ValueKind::Symbol(id) => Some(resolve_sym(id)),
        ValueKind::Cons => {
            let car = event.cons_car();
            match symbol_mode.unwrap(car).kind() {
                ValueKind::Symbol(id) => Some(resolve_sym(id)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn interactive_strip_event_modifier_prefixes(mut name: &str) -> &str {
    loop {
        if let Some(rest) = name.strip_prefix("C-") {
            name = rest;
            continue;
        }
        if let Some(rest) = name.strip_prefix("M-") {
            name = rest;
            continue;
        }
        if let Some(rest) = name.strip_prefix("S-") {
            name = rest;
            continue;
        }
        if let Some(rest) = name.strip_prefix("s-") {
            name = rest;
            continue;
        }
        if let Some(rest) = name.strip_prefix("H-") {
            name = rest;
            continue;
        }
        if let Some(rest) = name.strip_prefix("A-") {
            name = rest;
            continue;
        }
        break;
    }
    name
}

fn interactive_event_is_down_event(event: &Value, symbol_mode: SymbolMode) -> bool {
    let Some(name) = interactive_event_symbol_name(event, symbol_mode) else {
        return false;
    };
    interactive_strip_event_modifier_prefixes(name).starts_with("down-")
}

fn interactive_last_key_sequence_event(sequence: &Value) -> Option<Value> {
    match sequence.kind() {
        ValueKind::Veclike(VecLikeType::Vector) => sequence.as_vector_data().and_then(|v| v.last()),
        _ => None,
    }
}

fn interactive_capture_up_event_in_eval(
    eval: &mut Context,
    sequence: &Value,
    context: &mut InteractiveInvocationContext,
) -> Result<(), Flow> {
    let symbol_mode = eval.symbol_mode();
    context.set_pending_up_event(None);
    if interactive_last_key_sequence_event(sequence)
        .is_some_and(|event| interactive_event_is_down_event(&event, symbol_mode))
    {
        let up_event = super::keyboard::builtin_read_event(eval, &[])?;
        if !up_event.is_nil() {
            context.set_pending_up_event(Some(up_event));
        }
    }
    Ok(())
}

fn interactive_capture_up_event_in_vm_batch_runtime(
    shared: &mut super::eval::Context,
    sequence: &Value,
    context: &mut InteractiveInvocationContext,
) -> Result<(), Flow> {
    let symbol_mode = shared.symbol_mode();
    context.set_pending_up_event(None);
    if interactive_last_key_sequence_event(sequence)
        .is_some_and(|event| interactive_event_is_down_event(&event, symbol_mode))
    {
        // GNU reads the up event with `Fread_event`, which checks `inhibit-interaction` first.
        crate::emacs_core::minibuffer::barf_if_interaction_inhibited(shared)?;
        if let Some(up_event) = super::keyboard::builtin_read_event_in_runtime(shared, &[])?
            && !up_event.is_nil()
        {
            context.set_pending_up_event(Some(up_event));
        }
    }
    Ok(())
}

/// `U`: the up event that a `k` or `K` letter left pending, as a one-event
/// vector, or nil when there is none (callint.c:597-604).  GNU fills
/// `visargs` only when there is an event.
fn interactive_push_u_arg(
    args: &mut Vec<Value>,
    context: &mut InteractiveInvocationContext,
) -> InteractiveVisibleArg {
    match context.take_pending_up_event() {
        Some(event) => {
            args.push(Value::vector(vec![event]));
            InteractiveVisibleArg::KeyDescription
        }
        None => {
            args.push(Value::NIL);
            InteractiveVisibleArg::Unset
        }
    }
}

/// Route symbol-value reads through the full GNU lookup path so
/// LOCALIZED BLV / FORWARDED slot / specpdl let-binding state is
/// observed. See the extended comment on the identical helper in
/// `builtins/misc_eval.rs` (audit finding #3 in
/// `drafts/regex-search-audit.md`).
fn dynamic_or_global_symbol_value(eval: &Context, name: &str) -> Option<Value> {
    let id = crate::emacs_core::intern::intern(name);
    eval.eval_symbol_by_id(id).ok()
}

/// [`dynamic_or_global_symbol_value`] with a pre-resolved identity.
fn dynamic_or_global_symbol_value_by_id(eval: &Context, id: SymId) -> Option<Value> {
    eval.eval_symbol_by_id(id).ok()
}

// Fixed GNU spellings the interactive self-insert path probes on every
// command. Each previously went through a fresh `intern` at the call site;
// each handle is a compile-time id and caches no value.
static LAST_COMMAND_EVENT: WellKnown = WellKnown::LastCommandEvent;
static ABBREV_MODE: WellKnown = WellKnown::AbbrevMode;
static EXPAND_ABBREV: WellKnown = WellKnown::ExpandAbbrev;
static NO_SELF_INSERT: WellKnown = WellKnown::NoSelfInsert;
static OVERWRITE_MODE: WellKnown = WellKnown::OverwriteMode;
static OVERWRITE_MODE_BINARY: WellKnown = WellKnown::OverwriteModeBinary;
static UNDO_AUTO_AMALGAMATE: WellKnown = WellKnown::UndoAutoAmalgamate;
static AUTO_FILL_FUNCTION: std::sync::LazyLock<SymId> =
    std::sync::LazyLock::new(|| crate::emacs_core::intern::intern("auto-fill-function"));

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn dynamic_buffer_or_global_symbol_value(
    eval: &Context,
    buf: &crate::buffer::Buffer,
    name: &str,
) -> Option<Value> {
    dynamic_buffer_or_global_symbol_value_in_state(eval.variables(), &[], buf, name)
}

fn dynamic_buffer_or_global_symbol_value_in_state(
    vars: VariableView<'_>,
    _dynamic: &[OrderedRuntimeBindingMap],
    buf: &crate::buffer::Buffer,
    name: &str,
) -> Option<Value> {
    vars.value_in_buffer(Some(buf), crate::emacs_core::intern::intern(name))
}

/// [`dynamic_buffer_or_global_symbol_value_in_state`] for a fixed GNU
/// spelling: same buffer-slot / buffer-local / global precedence, by identity.
fn dynamic_buffer_or_global_symbol_value_fixed(
    vars: VariableView<'_>,
    buf: Option<&crate::buffer::Buffer>,
    symbol: crate::emacs_core::intern::WellKnown,
) -> Option<Value> {
    vars.value_in_buffer(buf, symbol.id())
}

fn prefix_numeric_value(value: &Value) -> i64 {
    crate::emacs_core::prefix::prefix_numeric_value(value)
}

fn interactive_prefix_raw_arg(eval: &Context, kind: CommandInvocationKind) -> Value {
    interactive_prefix_raw_arg_in_state(
        eval.variables(),
        eval.edit.buffers.current_buffer(),
        &[],
        kind,
    )
}

fn interactive_prefix_raw_arg_in_state(
    vars: VariableView<'_>,
    buf: Option<&crate::buffer::Buffer>,
    dynamic: &[OrderedRuntimeBindingMap],
    kind: CommandInvocationKind,
) -> Value {
    let symbol = match kind {
        CommandInvocationKind::CallInteractively => {
            crate::emacs_core::intern::WellKnown::CurrentPrefixArg
        }
        CommandInvocationKind::CommandExecute => crate::emacs_core::intern::WellKnown::PrefixArg,
    };
    let _ = dynamic;
    dynamic_buffer_or_global_symbol_value_fixed(vars, buf, symbol).unwrap_or(Value::NIL)
}

fn interactive_prefix_numeric_arg(eval: &Context, kind: CommandInvocationKind) -> Value {
    let raw = interactive_prefix_raw_arg(eval, kind);
    Value::fixnum(prefix_numeric_value(&raw))
}

fn interactive_prefix_numeric_arg_in_state(
    vars: VariableView<'_>,
    buf: Option<&crate::buffer::Buffer>,
    dynamic: &[OrderedRuntimeBindingMap],
    kind: CommandInvocationKind,
) -> Value {
    let raw = interactive_prefix_raw_arg_in_state(vars, buf, dynamic, kind);
    Value::fixnum(prefix_numeric_value(&raw))
}

fn interactive_region_args(eval: &Context, missing_mark_signal: &str) -> Result<Vec<Value>, Flow> {
    interactive_region_args_in_buffers(&eval.edit.buffers, missing_mark_signal)
}

fn interactive_region_args_in_buffers(
    buffers: &crate::buffer::BufferManager,
    missing_mark_signal: &str,
) -> Result<Vec<Value>, Flow> {
    let buf = buffers
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let mark = buf.mark_emacs_byte_pos().ok_or_else(|| {
        signal(
            missing_mark_signal,
            vec![Value::string(
                "The mark is not set now, so there is no region",
            )],
        )
    })?;
    let pt = buf.point_emacs_byte_pos();
    let beg = pt.min(mark);
    let end = pt.max(mark);
    // Region-taking builtins use Emacs-style 1-based character positions.
    let beg_char = buf.emacs_byte_pos_to_lisp_char_pos(beg).as_i64();
    let end_char = buf.emacs_byte_pos_to_lisp_char_pos(end).as_i64();
    Ok(vec![Value::fixnum(beg_char), Value::fixnum(end_char)])
}

fn interactive_point_arg(eval: &Context) -> Result<Value, Flow> {
    interactive_point_arg_in_buffers(&eval.edit.buffers)
}

fn interactive_point_arg_in_buffers(buffers: &crate::buffer::BufferManager) -> Result<Value, Flow> {
    let buf = buffers
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let point_char = buf.point_lisp_char_pos().as_i64();
    Ok(Value::fixnum(point_char))
}

fn interactive_mark_arg(eval: &Context) -> Result<Value, Flow> {
    interactive_mark_arg_in_buffers(&eval.edit.buffers)
}

fn interactive_mark_arg_in_buffers(buffers: &crate::buffer::BufferManager) -> Result<Value, Flow> {
    let buf = buffers
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    buf.mark_emacs_byte_pos()
        .ok_or_else(|| signal("error", vec![Value::string("The mark is not set now")]))?;
    let mark_char = buf
        .mark_char_pos()
        .expect("mark byte/char stay in sync")
        .get() as i64
        + 1;
    Ok(Value::fixnum(mark_char))
}

fn interactive_current_buffer_default(buffers: &crate::buffer::BufferManager) -> Value {
    buffers
        .current_buffer_id()
        .map(Value::make_buffer)
        .unwrap_or(Value::NIL)
}

fn interactive_other_buffer_default(buffers: &mut crate::buffer::BufferManagerMut<'_>) -> Value {
    let avoid = interactive_current_buffer_default(buffers);
    super::builtins::other_buffer_impl(buffers, &[avoid]).unwrap_or(Value::NIL)
}

fn interactive_last_input_event_with_parameters_in_state(
    vars: VariableView<'_>,
    buf: Option<&crate::buffer::Buffer>,
    _dynamic: &[OrderedRuntimeBindingMap],
) -> Option<Value> {
    let event = dynamic_buffer_or_global_symbol_value_fixed(
        vars,
        buf,
        crate::emacs_core::intern::WellKnown::LastInputEvent,
    )?;
    interactive_event_with_parameters_p(&event).then_some(event)
}

fn interactive_next_event_with_parameters_in_state(
    vars: VariableView<'_>,
    buf: Option<&crate::buffer::Buffer>,
    dynamic: &[OrderedRuntimeBindingMap],
    context: &mut InteractiveInvocationContext,
) -> Option<Value> {
    if context.has_command_keys_context() {
        return interactive_next_event_with_parameters_from_keys(context);
    }
    interactive_last_input_event_with_parameters_in_state(vars, buf, dynamic)
}

#[allow(dead_code, clippy::too_many_arguments)] // explicit split-state compatibility seam
fn interactive_args_from_string_code_in_state(
    vars: VariableView<'_>,
    dynamic: &mut Vec<OrderedRuntimeBindingMap>,
    buffers: &mut crate::buffer::BufferManagerMut<'_>,
    _custom: &crate::emacs_core::custom::CustomManager,
    _specpdl: &[crate::emacs_core::eval::SpecBinding],
    code: &crate::heap_types::LispString,
    kind: CommandInvocationKind,
    context: &mut InteractiveInvocationContext,
) -> Result<Option<Vec<Value>>, Flow> {
    let parsed = parse_interactive_code_entries(code);
    // Defer before any effect: Lisp hooks and shift-selection policy cannot
    // execute through this split-state seam, and prefix order is observable.
    if parsed
        .prefix_flags()
        .iter()
        .any(|flag| flag.requires_runtime())
    {
        return Ok(None);
    }
    for flag in parsed.prefix_flags() {
        match flag {
            InteractivePrefixFlag::RequireWritableBuffer => {
                interactive_require_writable_current_buffer_in_state(vars, dynamic, buffers)?;
            }
            InteractivePrefixFlag::SelectEventWindow
            | InteractivePrefixFlag::HandleShiftSelection => {
                unreachable!("runtime prefixes were deferred above");
            }
        }
    }
    if parsed.entries().is_empty() {
        return Ok(Some(Vec::new()));
    }

    let mut args = Vec::new();
    for (letter, _prompt) in parsed.entries().iter().cloned() {
        let Some(control) = InteractiveControlLetter::from_char(letter) else {
            return Ok(None);
        };
        match control {
            InteractiveControlLetter::Point => {
                args.push(interactive_point_arg_in_buffers(buffers)?)
            }
            InteractiveControlLetter::InvokingEvent => {
                if let Some(event) = interactive_next_event_with_parameters_in_state(
                    vars,
                    buffers.current_buffer(),
                    dynamic,
                    context,
                ) {
                    args.push(event);
                } else {
                    return Err(signal(
                        "error",
                        vec![Value::string(
                            "command must be bound to an event with parameters",
                        )],
                    ));
                }
            }
            InteractiveControlLetter::Ignore => args.push(Value::NIL),
            InteractiveControlLetter::Mark => args.push(interactive_mark_arg_in_buffers(buffers)?),
            InteractiveControlLetter::NumberOrPrefix => {
                let raw = interactive_prefix_raw_arg_in_state(
                    vars,
                    buffers.current_buffer(),
                    dynamic.as_slice(),
                    kind,
                );
                if raw.is_nil() {
                    return Ok(None);
                }
                args.push(Value::fixnum(prefix_numeric_value(&raw)));
            }
            InteractiveControlLetter::NumericPrefix => {
                args.push(interactive_prefix_numeric_arg_in_state(
                    vars,
                    buffers.current_buffer(),
                    dynamic.as_slice(),
                    kind,
                ))
            }
            InteractiveControlLetter::RawPrefix => args.push(interactive_prefix_raw_arg_in_state(
                vars,
                buffers.current_buffer(),
                dynamic.as_slice(),
                kind,
            )),
            InteractiveControlLetter::Region => {
                args.extend(interactive_region_args_in_buffers(buffers, "error")?)
            }
            InteractiveControlLetter::UpEvent => args.push(Value::NIL),
            InteractiveControlLetter::CodingSystemWithPrefix => {
                let raw = interactive_prefix_raw_arg_in_state(
                    vars,
                    buffers.current_buffer(),
                    dynamic.as_slice(),
                    kind,
                );
                if raw.is_nil() {
                    args.push(Value::NIL);
                } else {
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        }
    }

    Ok(Some(args))
}

fn interactive_args_from_string_code_in_vm_runtime(
    shared: &mut super::eval::Context,
    code: &crate::heap_types::LispString,
    kind: CommandInvocationKind,
    context: &mut InteractiveInvocationContext,
) -> Result<Option<Vec<Value>>, Flow> {
    let roots = shared.save_specpdl_roots();
    let result = (|| -> Result<Option<Vec<Value>>, Flow> {
        let parsed = parse_interactive_code_entries(code);
        interactive_apply_prefix_flags(shared, parsed.prefix_flags(), context)?;
        if parsed.entries().is_empty() {
            return Ok(Some(Vec::new()));
        }

        let mut args = Vec::new();
        let mut visible_args = Vec::new();
        for (letter, prompt) in parsed.entries().iter().cloned() {
            let prompt = interactive_prompt_with_visible_args(shared, &prompt, &visible_args)?;
            let args_before = args.len();
            let Some(control) = InteractiveControlLetter::from_char(letter) else {
                return Ok(None);
            };
            let visible = match control {
                InteractiveControlLetter::FunctionName | InteractiveControlLetter::Command => {
                    let letter_args = [Value::heap_string(prompt.clone())];
                    super::minibuffer::builtin_read_command_in_runtime(shared, &letter_args)?;
                    let name = super::minibuffer::finish_read_command_name_with_minibuffer(
                        &letter_args,
                        |minibuffer_args| {
                            super::minibuffer::finish_read_from_minibuffer_in_vm_runtime(
                                shared,
                                minibuffer_args,
                            )
                        },
                    )?;
                    shared.push_specpdl_root(name);
                    args.push(super::minibuffer::intern_read_command_name(name));
                    InteractiveVisibleArg::ReadString(name)
                }
                InteractiveControlLetter::ExistingBuffer => {
                    let default = interactive_current_buffer_default(&shared.edit.buffers);
                    let letter_args = [Value::heap_string(prompt.clone()), default, Value::T];
                    args.push(super::minibuffer::finish_read_buffer_in_vm_runtime(
                        shared,
                        &letter_args,
                    )?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Buffer => {
                    let default =
                        interactive_other_buffer_default(&mut shared.buffer_manager_view_mut());
                    let letter_args = [Value::heap_string(prompt.clone()), default, Value::NIL];
                    args.push(super::minibuffer::finish_read_buffer_in_vm_runtime(
                        shared,
                        &letter_args,
                    )?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Character => {
                    let letter_args = [Value::heap_string(prompt.clone())];
                    // GNU reads it with `Fread_char`, which checks `inhibit-interaction` first.
                    crate::emacs_core::minibuffer::barf_if_interaction_inhibited(shared)?;
                    let arg = if let Some(arg) =
                        super::keyboard::builtin_read_char_in_runtime(shared, &letter_args)?
                    {
                        arg
                    } else {
                        super::keyboard::finish_read_char_interactive_in_runtime(
                            shared,
                            &letter_args,
                        )?
                    };
                    args.push(arg);
                    InteractiveVisibleArg::CharToString
                }
                InteractiveControlLetter::Point => {
                    args.push(interactive_point_arg_in_buffers(&shared.edit.buffers)?);
                    InteractiveVisibleArg::Unset
                }
                control @ (InteractiveControlLetter::DirectoryName
                | InteractiveControlLetter::ExistingFile
                | InteractiveControlLetter::File
                | InteractiveControlLetter::FileWithDirectoryDefault) => {
                    args.push(
                        InteractiveFileNameKind::from_control_letter(control)
                            .expect("file-name control letter must have a typed reader policy")
                            .read(shared, Value::heap_string(prompt.clone()))?,
                    );
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::InvokingEvent => {
                    if let Some(event) = interactive_next_event_with_parameters_in_state(
                        shared.variables(),
                        shared.edit.buffers.current_buffer(),
                        &[],
                        context,
                    ) {
                        args.push(event);
                        InteractiveVisibleArg::Unset
                    } else {
                        return Err(signal(
                            "error",
                            vec![Value::string(
                                "command must be bound to an event with parameters",
                            )],
                        ));
                    }
                }
                InteractiveControlLetter::Ignore => {
                    args.push(Value::NIL);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::KeySequence => {
                    let letter_args = [Value::heap_string(prompt.clone())];
                    let arg = if let Some(arg) =
                        super::keyboard::builtin_read_key_sequence_in_runtime(shared, &letter_args)?
                    {
                        arg
                    } else {
                        super::keyboard::finish_read_key_sequence_interactive_in_runtime(
                            shared,
                            super::keyboard::read_key_sequence_options_from_args(&letter_args),
                        )?
                    };
                    interactive_capture_up_event_in_vm_batch_runtime(shared, &arg, context)?;
                    args.push(arg);
                    InteractiveVisibleArg::KeyDescription
                }
                InteractiveControlLetter::KeySequenceVector => {
                    let letter_args = [Value::heap_string(prompt.clone())];
                    let arg = if let Some(arg) =
                        super::keyboard::builtin_read_key_sequence_vector_in_runtime(
                            shared,
                            &letter_args,
                        )? {
                        arg
                    } else {
                        super::keyboard::finish_read_key_sequence_vector_interactive_in_runtime(
                            shared,
                            super::keyboard::read_key_sequence_options_from_args(&letter_args),
                        )?
                    };
                    interactive_capture_up_event_in_vm_batch_runtime(shared, &arg, context)?;
                    args.push(arg);
                    InteractiveVisibleArg::KeyDescription
                }
                InteractiveControlLetter::StringWithInputMethod => {
                    let letter_args = [
                        Value::heap_string(prompt.clone()),
                        Value::NIL,
                        Value::NIL,
                        Value::NIL,
                        Value::T,
                    ];
                    super::minibuffer::builtin_read_string_in_runtime(shared, &letter_args)?;
                    args.push(super::minibuffer::finish_read_string_with_minibuffer(
                        &letter_args,
                        |minibuffer_args| {
                            super::minibuffer::finish_read_from_minibuffer_in_vm_runtime(
                                shared,
                                minibuffer_args,
                            )
                        },
                    )?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Mark => {
                    args.push(interactive_mark_arg_in_buffers(&shared.edit.buffers)?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::NumberOrPrefix => {
                    let raw = interactive_prefix_raw_arg_in_state(
                        shared.variables(),
                        shared.edit.buffers.current_buffer(),
                        &[],
                        kind,
                    );
                    if raw.is_nil() {
                        args.push(
                            CallintLispFunction::ReadNumber
                                .call(shared, vec![Value::heap_string(prompt.clone())])?,
                        );
                        InteractiveVisibleArg::NumberToString
                    } else {
                        args.push(Value::fixnum(prefix_numeric_value(&raw)));
                        InteractiveVisibleArg::Unset
                    }
                }
                InteractiveControlLetter::NumericPrefix => {
                    args.push(interactive_prefix_numeric_arg_in_state(
                        shared.variables(),
                        shared.edit.buffers.current_buffer(),
                        &[],
                        kind,
                    ));
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::RawPrefix => {
                    args.push(interactive_prefix_raw_arg_in_state(
                        shared.variables(),
                        shared.edit.buffers.current_buffer(),
                        &[],
                        kind,
                    ));
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Region => {
                    args.extend(interactive_region_args_in_buffers(
                        &shared.edit.buffers,
                        "error",
                    )?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::ActiveRegion => {
                    if CallintLispFunction::UseRegionP
                        .call(shared, vec![])?
                        .is_truthy()
                    {
                        args.extend(interactive_region_args_in_buffers(
                            &shared.edit.buffers,
                            "error",
                        )?);
                    } else {
                        args.push(Value::NIL);
                        args.push(Value::NIL);
                    }
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Number => {
                    args.push(
                        CallintLispFunction::ReadNumber
                            .call(shared, vec![Value::heap_string(prompt.clone())])?,
                    );
                    InteractiveVisibleArg::NumberToString
                }
                InteractiveControlLetter::String => {
                    let letter_args = [Value::heap_string(prompt.clone())];
                    super::minibuffer::builtin_read_string_in_runtime(shared, &letter_args)?;
                    args.push(super::minibuffer::finish_read_string_with_minibuffer(
                        &letter_args,
                        |minibuffer_args| {
                            super::minibuffer::finish_read_from_minibuffer_in_vm_runtime(
                                shared,
                                minibuffer_args,
                            )
                        },
                    )?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Symbol => {
                    let letter_args = [Value::heap_string(prompt.clone())];
                    super::minibuffer::builtin_read_string_in_runtime(shared, &letter_args)?;
                    let sym_name = super::minibuffer::finish_read_string_with_minibuffer(
                        &letter_args,
                        |minibuffer_args| {
                            super::minibuffer::finish_read_from_minibuffer_in_vm_runtime(
                                shared,
                                minibuffer_args,
                            )
                        },
                    )?;
                    shared.push_specpdl_root(sym_name);
                    if let Some(name) = sym_name.as_utf8_str() {
                        args.push(Value::symbol(name));
                    } else {
                        return Ok(None);
                    }
                    InteractiveVisibleArg::ReadString(sym_name)
                }
                InteractiveControlLetter::Expression => {
                    args.push(
                        CallintLispFunction::ReadMinibuffer
                            .call(shared, vec![Value::heap_string(prompt)])?,
                    );
                    InteractiveVisibleArg::LastMinibufferString
                }
                InteractiveControlLetter::EvalExpression => {
                    args.push(
                        CallintLispFunction::EvalMinibuffer
                            .call(shared, vec![Value::heap_string(prompt)])?,
                    );
                    InteractiveVisibleArg::LastMinibufferString
                }
                InteractiveControlLetter::UpEvent => interactive_push_u_arg(&mut args, context),
                InteractiveControlLetter::Variable => {
                    let letter_args = [Value::heap_string(prompt.clone())];
                    super::minibuffer::builtin_read_variable_in_runtime(shared, &letter_args)?;
                    args.push(super::minibuffer::finish_read_variable_with_minibuffer(
                        &letter_args,
                        |minibuffer_args| {
                            super::minibuffer::finish_read_from_minibuffer_in_vm_runtime(
                                shared,
                                minibuffer_args,
                            )
                        },
                    )?);
                    InteractiveVisibleArg::LastMinibufferString
                }
                InteractiveControlLetter::CodingSystem => {
                    args.push(super::minibuffer::builtin_read_coding_system(
                        shared,
                        &[Value::heap_string(prompt.clone())],
                    )?);
                    InteractiveVisibleArg::LastMinibufferString
                }
                InteractiveControlLetter::CodingSystemWithPrefix => {
                    let raw = interactive_prefix_raw_arg_in_state(
                        shared.variables(),
                        shared.edit.buffers.current_buffer(),
                        &[],
                        kind,
                    );
                    if raw.is_nil() {
                        args.push(Value::NIL);
                        InteractiveVisibleArg::Unset
                    } else {
                        args.push(interactive_read_coding_system_optional_arg(shared, prompt)?);
                        InteractiveVisibleArg::LastMinibufferString
                    }
                }
            };
            root_new_interactive_args(shared, &args, &mut visible_args, args_before, visible)?;
        }

        Ok(Some(args))
    })();
    shared.restore_specpdl_roots(roots);
    result
}

fn interactive_read_coding_system_optional_arg(
    eval: &mut super::eval::Context,
    prompt: crate::heap_types::LispString,
) -> Result<Value, Flow> {
    match super::minibuffer::builtin_read_coding_system(eval, &[Value::heap_string(prompt)])
        .kinded()
    {
        Ok(value) => Ok(value),
        Err(FlowKind::Signal(sig)) if sig.symbol == intern("end-of-file") => Ok(Value::NIL),
        Err(flow) => Err(Flow::from_kind(flow)),
    }
}

fn interactive_buffer_read_only_active_in_state(
    vars: VariableView<'_>,
    _dynamic: &[OrderedRuntimeBindingMap],
    buf: &crate::buffer::Buffer,
) -> bool {
    if buf.get_read_only() {
        return true;
    }
    dynamic_buffer_or_global_symbol_value_fixed(
        vars,
        Some(buf),
        crate::emacs_core::intern::WellKnown::BufferReadOnly,
    )
    .is_some_and(|v| v.is_truthy())
}

fn interactive_require_writable_current_buffer_in_state(
    vars: VariableView<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    buffers: &crate::buffer::BufferManager,
) -> Result<(), Flow> {
    let Some(buf) = buffers.current_buffer() else {
        return Ok(());
    };
    if dynamic_buffer_or_global_symbol_value_fixed(
        vars,
        Some(buf),
        crate::emacs_core::intern::WellKnown::InhibitReadOnly,
    )
    .is_some_and(|v| v.is_truthy())
    {
        return Ok(());
    }
    if interactive_buffer_read_only_active_in_state(vars, dynamic, buf) {
        return Err(signal(
            LispCondition::BufferReadOnly,
            vec![buf.name_value()],
        ));
    }
    Ok(())
}

fn interactive_first_event_with_parameters_from_keys(
    context: &InteractiveInvocationContext,
) -> Option<Value> {
    context
        .command_keys()
        .iter()
        .copied()
        .find(interactive_event_with_parameters_p)
}

fn interactive_first_event_with_parameters(
    eval: &Context,
    context: &InteractiveInvocationContext,
) -> Option<Value> {
    if context.has_command_keys_context() {
        return interactive_first_event_with_parameters_from_keys(context);
    }
    interactive_last_input_event_with_parameters(eval)
}

fn interactive_event_target_window(event: &Value) -> Option<Value> {
    let event_slots = crate::emacs_core::value::list_to_vec(event)?;
    let mut position = *event_slots.get(1)?;
    if let Some(positions) = crate::emacs_core::value::list_to_vec(&position)
        && let Some(first_position) = positions.first()
    {
        position = *first_position;
    }
    let position_slots = crate::emacs_core::value::list_to_vec(&position)?;
    let first = *position_slots.first()?;
    if first.is_window() { Some(first) } else { None }
}

fn interactive_inactive_minibuffer_target_p(
    eval: &Context,
    window_id: crate::window::WindowId,
) -> bool {
    eval.frame_manager()
        .frame_list()
        .into_iter()
        .any(|frame_id| {
            eval.frame_manager()
                .get(frame_id)
                .is_some_and(|frame| frame.minibuffer_window == Some(window_id))
        })
        && (*eval.active_minibuffer_window()) != Some(window_id)
}

fn interactive_select_window_from_prefix_context(
    eval: &mut Context,
    context: &InteractiveInvocationContext,
) -> Result<(), Flow> {
    let Some(event) = interactive_first_event_with_parameters(eval, context) else {
        return Ok(());
    };
    let Some(window_value) = interactive_event_target_window(&event) else {
        return Ok(());
    };
    if !window_value.is_window() {
        return Ok(());
    };
    let Some(wid) = window_value.as_window_id() else {
        return Ok(());
    };
    let window_id = crate::window::WindowId(wid);
    if interactive_inactive_minibuffer_target_p(eval, window_id) {
        return Err(signal(
            "error",
            vec![Value::string(
                "Attempt to select inactive minibuffer window",
            )],
        ));
    }

    eval.run_hook_if_bound("mouse-leave-buffer-hook")?;
    crate::emacs_core::window_cmds::builtin_select_window(eval, &[window_value, Value::NIL])?;
    Ok(())
}

fn interactive_apply_prefix_flags(
    eval: &mut Context,
    prefix_flags: &[InteractivePrefixFlag],
    context: &InteractiveInvocationContext,
) -> Result<(), Flow> {
    for prefix_flag in prefix_flags {
        match prefix_flag {
            InteractivePrefixFlag::RequireWritableBuffer => {
                interactive_require_writable_current_buffer_in_state(
                    eval.variables(),
                    &[],
                    &eval.edit.buffers,
                )?
            }
            InteractivePrefixFlag::SelectEventWindow => {
                interactive_select_window_from_prefix_context(eval, context)?
            }
            InteractivePrefixFlag::HandleShiftSelection => {
                // GNU callint.c calls the Lisp policy before acquiring arguments.
                // It owns temporary activation, anchor preservation, mark hooks,
                // and restoration of buffer-local transient-mark-mode.
                CallintLispFunction::HandleShiftSelection.call(eval, vec![])?;
            }
        }
    }
    Ok(())
}

fn interactive_event_with_parameters_p(event: &Value) -> bool {
    event.is_cons()
}

fn interactive_next_event_with_parameters_from_keys(
    context: &mut InteractiveInvocationContext,
) -> Option<Value> {
    context.next_event_with_parameters()
}

fn interactive_last_input_event_with_parameters(eval: &Context) -> Option<Value> {
    let event = dynamic_or_global_symbol_value(eval, "last-input-event")?;
    interactive_event_with_parameters_p(&event).then_some(event)
}

fn interactive_next_event_with_parameters(
    eval: &Context,
    context: &mut InteractiveInvocationContext,
) -> Option<Value> {
    if context.has_command_keys_context() {
        return interactive_next_event_with_parameters_from_keys(context);
    }
    interactive_last_input_event_with_parameters(eval)
}

fn interactive_prompt_with_visible_args(
    eval: &mut Context,
    prompt: &crate::heap_types::LispString,
    visible_args: &[Value],
) -> Result<crate::heap_types::LispString, Flow> {
    let mut format_args = Vec::with_capacity(visible_args.len() + 1);
    format_args.push(Value::heap_string(prompt.clone()));
    format_args.extend_from_slice(visible_args);
    let roots = eval.save_specpdl_roots();
    for value in &format_args {
        eval.push_specpdl_root(*value);
    }
    let formatted = super::builtins::dispatch_builtin_by_id(
        eval,
        crate::emacs_core::intern::WellKnown::FormatMessage.id(),
        format_args,
    )
    .expect("format-message builtin should be registered");
    eval.restore_specpdl_roots(roots);
    let formatted = formatted?;
    formatted.as_lisp_string().cloned().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), formatted],
        )
    })
}

/// Root the arguments one control letter appended, and append their
/// `visargs` slots so that `visible_args` stays index-aligned with `args`.
/// `r` and `R` append two arguments, and GNU leaves both slots nil.
fn root_new_interactive_args(
    eval: &mut Context,
    args: &[Value],
    visible_args: &mut Vec<Value>,
    args_before: usize,
    visible: InteractiveVisibleArg,
) -> Result<(), Flow> {
    for value in &args[args_before..] {
        eval.push_specpdl_root(*value);
    }
    for value in &args[args_before..] {
        let shown = visible.visible_value(eval, *value)?;
        eval.push_specpdl_root(shown);
        visible_args.push(shown);
    }
    debug_assert_eq!(visible_args.len(), args.len());
    Ok(())
}

/// GNU `Fcall_interactively` (src/callint.c) signals this with `error`, whose format string goes
/// through `doprnt`: the grave accent and apostrophe around `%c` follow `text-quoting-style`, but
/// the letter itself is inserted as it is, and the octal code takes 3 digits (`%03o`).
fn invalid_interactive_control_letter_error(eval: &Context, letter: char) -> Flow {
    let codepoint = letter as u32;
    let style = eval.effective_text_quoting_style();
    let open = crate::emacs_core::coding::requote_c_error_message("`", style);
    let close = crate::emacs_core::coding::requote_c_error_message("'", style);
    signal(
        "error",
        vec![Value::string(format!(
            "Invalid control letter {open}{letter}{close} (#o{codepoint:03o}, #x{codepoint:04x}) in interactive calling string"
        ))],
    )
}

fn interactive_args_from_string_code(
    eval: &mut Context,
    code: &crate::heap_types::LispString,
    kind: CommandInvocationKind,
    context: &mut InteractiveInvocationContext,
) -> Result<Option<Vec<Value>>, Flow> {
    let roots = eval.save_specpdl_roots();
    let result = (|| -> Result<Option<Vec<Value>>, Flow> {
        let parsed = parse_interactive_code_entries(code);
        interactive_apply_prefix_flags(eval, parsed.prefix_flags(), context)?;
        if parsed.entries().is_empty() {
            return Ok(Some(Vec::new()));
        }

        let mut args = Vec::new();
        let mut visible_args = Vec::new();
        // Args collected by EARLIER spec letters (fresh minibuffer strings,
        // key-sequence vectors, up-event conses) live only in these Rust
        // Vecs while LATER letters run arbitrary Lisp in the minibuffer.
        // Re-thread everything collected so far onto a single rooted holder
        // slot at each iteration (spec entries are few, so the rebuild is
        // trivially cheap).
        let args_root_slot = eval.push_specpdl_root_slot(Value::NIL);
        for (letter, prompt) in parsed.entries().iter().cloned() {
            let mut holder = Value::NIL;
            for value in args.iter().chain(context.pending_up_event().iter()) {
                if value.is_heap_object() {
                    holder = Value::cons(*value, holder);
                }
            }
            eval.set_specpdl_root_slot(&args_root_slot, holder);
            let prompt = interactive_prompt_with_visible_args(eval, &prompt, &visible_args)?;
            let args_before = args.len();
            let control = InteractiveControlLetter::from_char(letter)
                .ok_or_else(|| invalid_interactive_control_letter_error(eval, letter))?;
            let visible = match control {
                InteractiveControlLetter::FunctionName | InteractiveControlLetter::Command => {
                    let letter_args = [Value::heap_string(prompt)];
                    super::minibuffer::builtin_read_command_in_runtime(eval, &letter_args)?;
                    let name = super::minibuffer::finish_read_command_name_with_minibuffer(
                        &letter_args,
                        |minibuffer_args| {
                            super::minibuffer::builtin_read_from_minibuffer(eval, minibuffer_args)
                        },
                    )?;
                    eval.push_specpdl_root(name);
                    args.push(super::minibuffer::intern_read_command_name(name));
                    InteractiveVisibleArg::ReadString(name)
                }
                InteractiveControlLetter::ExistingBuffer => {
                    args.push(super::minibuffer::builtin_read_buffer(
                        eval,
                        &[
                            Value::heap_string(prompt),
                            interactive_current_buffer_default(&eval.edit.buffers),
                            Value::T,
                        ],
                    )?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Buffer => {
                    let default =
                        interactive_other_buffer_default(&mut eval.buffer_manager_view_mut());
                    args.push(super::minibuffer::builtin_read_buffer(
                        eval,
                        &[Value::heap_string(prompt), default, Value::NIL],
                    )?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Character => {
                    args.push(super::keyboard::builtin_read_char(
                        eval,
                        &[Value::heap_string(prompt)],
                    )?);
                    InteractiveVisibleArg::CharToString
                }
                InteractiveControlLetter::Point => {
                    args.push(interactive_point_arg(eval)?);
                    InteractiveVisibleArg::Unset
                }
                control @ (InteractiveControlLetter::DirectoryName
                | InteractiveControlLetter::ExistingFile
                | InteractiveControlLetter::File
                | InteractiveControlLetter::FileWithDirectoryDefault) => {
                    args.push(
                        InteractiveFileNameKind::from_control_letter(control)
                            .expect("file-name control letter must have a typed reader policy")
                            .read(eval, Value::heap_string(prompt))?,
                    );
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::InvokingEvent => {
                    if let Some(event) = interactive_next_event_with_parameters(eval, context) {
                        args.push(event);
                        InteractiveVisibleArg::Unset
                    } else {
                        return Err(signal(
                            "error",
                            vec![Value::string(
                                "command must be bound to an event with parameters",
                            )],
                        ));
                    }
                }
                InteractiveControlLetter::Ignore => {
                    args.push(Value::NIL);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::KeySequence => {
                    let arg = super::keyboard::builtin_read_key_sequence(
                        eval,
                        &[Value::heap_string(prompt)],
                    )?;
                    interactive_capture_up_event_in_eval(eval, &arg, context)?;
                    args.push(arg);
                    InteractiveVisibleArg::KeyDescription
                }
                InteractiveControlLetter::KeySequenceVector => {
                    let arg = super::keyboard::builtin_read_key_sequence_vector(
                        eval,
                        &[Value::heap_string(prompt)],
                    )?;
                    interactive_capture_up_event_in_eval(eval, &arg, context)?;
                    args.push(arg);
                    InteractiveVisibleArg::KeyDescription
                }
                InteractiveControlLetter::StringWithInputMethod => {
                    args.push(super::minibuffer::builtin_read_string(
                        eval,
                        &[Value::heap_string(prompt)],
                    )?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Mark => {
                    args.push(interactive_mark_arg(eval)?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::NumberOrPrefix => {
                    let raw = interactive_prefix_raw_arg(eval, kind);
                    if raw.is_nil() {
                        args.push(
                            CallintLispFunction::ReadNumber
                                .call(eval, vec![Value::heap_string(prompt)])?,
                        );
                        InteractiveVisibleArg::NumberToString
                    } else {
                        args.push(Value::fixnum(prefix_numeric_value(&raw)));
                        InteractiveVisibleArg::Unset
                    }
                }
                InteractiveControlLetter::NumericPrefix => {
                    args.push(interactive_prefix_numeric_arg(eval, kind));
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::RawPrefix => {
                    args.push(interactive_prefix_raw_arg(eval, kind));
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Region => {
                    args.extend(interactive_region_args(eval, "error")?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::ActiveRegion => {
                    let use_region = CallintLispFunction::UseRegionP
                        .call(eval, vec![])?
                        .is_truthy();
                    if use_region {
                        args.extend(interactive_region_args(eval, "error")?);
                    } else {
                        args.push(Value::NIL);
                        args.push(Value::NIL);
                    }
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Symbol => {
                    let sym_name = super::minibuffer::builtin_read_string(
                        eval,
                        &[Value::heap_string(prompt)],
                    )?;
                    eval.push_specpdl_root(sym_name);
                    if let Some(name) = sym_name.as_utf8_str() {
                        args.push(Value::symbol(name));
                    } else {
                        return Ok(None);
                    }
                    InteractiveVisibleArg::ReadString(sym_name)
                }
                InteractiveControlLetter::String => {
                    args.push(super::minibuffer::builtin_read_string(
                        eval,
                        &[Value::heap_string(prompt)],
                    )?);
                    InteractiveVisibleArg::Unset
                }
                InteractiveControlLetter::Number => {
                    args.push(
                        CallintLispFunction::ReadNumber
                            .call(eval, vec![Value::heap_string(prompt)])?,
                    );
                    InteractiveVisibleArg::NumberToString
                }
                InteractiveControlLetter::Expression => {
                    args.push(
                        CallintLispFunction::ReadMinibuffer
                            .call(eval, vec![Value::heap_string(prompt)])?,
                    );
                    InteractiveVisibleArg::LastMinibufferString
                }
                InteractiveControlLetter::EvalExpression => {
                    args.push(
                        CallintLispFunction::EvalMinibuffer
                            .call(eval, vec![Value::heap_string(prompt)])?,
                    );
                    InteractiveVisibleArg::LastMinibufferString
                }
                InteractiveControlLetter::UpEvent => interactive_push_u_arg(&mut args, context),
                InteractiveControlLetter::Variable => {
                    args.push(super::minibuffer::builtin_read_variable(
                        eval,
                        &[Value::heap_string(prompt)],
                    )?);
                    InteractiveVisibleArg::LastMinibufferString
                }
                InteractiveControlLetter::CodingSystem => {
                    args.push(super::minibuffer::builtin_read_coding_system(
                        eval,
                        &[Value::heap_string(prompt)],
                    )?);
                    InteractiveVisibleArg::LastMinibufferString
                }
                InteractiveControlLetter::CodingSystemWithPrefix => {
                    let raw = interactive_prefix_raw_arg(eval, kind);
                    if raw.is_nil() {
                        args.push(Value::NIL);
                        InteractiveVisibleArg::Unset
                    } else {
                        args.push(interactive_read_coding_system_optional_arg(eval, prompt)?);
                        InteractiveVisibleArg::LastMinibufferString
                    }
                }
            };
            root_new_interactive_args(eval, &args, &mut visible_args, args_before, visible)?;
        }

        Ok(Some(args))
    })();
    eval.restore_specpdl_roots(roots);
    result
}

/// The `command-history` form of each argument a string spec produces.
///
/// Returns `None` when the flattened table does not cover the arguments that
/// were actually resolved, which can only happen if a spec letter's argument
/// count drifts from `history_forms`; recording every argument by value is
/// then still correct for all but the position letters.
fn string_code_history_forms(
    code: &crate::heap_types::LispString,
    arg_count: usize,
) -> Option<Vec<ArgHistoryForm>> {
    let mut forms = Vec::with_capacity(arg_count);
    for (letter, _) in parse_interactive_code_entries(code)
        .entries()
        .iter()
        .cloned()
    {
        forms.extend_from_slice(InteractiveControlLetter::from_char(letter)?.history_forms());
    }
    (forms.len() == arg_count).then_some(forms)
}

/// GNU's `fix_command` (callint.c:175), which runs only for a Lisp-form
/// interactive spec.  It substitutes the replacements a command declares in its
/// `interactive-args` property, then drops trailing nil optional arguments so
/// the entry reads the way the user would type it.
fn fix_recorded_command_args(eval: &mut Context, function: Value, args: &mut Vec<Value>) {
    let symbol_mode = eval.symbol_mode();
    if args.is_empty() || function.as_symbol_id(symbol_mode).is_none() {
        return;
    }

    let reps = function
        .as_symbol_id(symbol_mode)
        .and_then(|symbol| {
            eval.obarray()
                .get_property_id(symbol, intern("interactive-args"))
        })
        .unwrap_or(Value::NIL);
    if reps.is_cons() {
        for (index, arg) in args.iter_mut().enumerate() {
            let key = Value::fixnum(index as i64);
            let mut tail = reps;
            while tail.is_cons() {
                let entry = tail.cons_car();
                if entry.is_cons() && entry.cons_car() == key {
                    *arg = entry.cons_cdr();
                    break;
                }
                tail = tail.cons_cdr();
            }
        }
    }

    // A `&rest' function has no fixed maximum arity, and GNU deliberately
    // leaves its trailing nils alone: they may be meaningful positionals.
    let Some((min_args, _max_args)) = fixed_arity_of_function(eval, function) else {
        return;
    };
    let Some(last_non_nil) = args.iter().rposition(|arg| !arg.is_nil()) else {
        return;
    };
    if last_non_nil > 0 && last_non_nil + 1 >= min_args {
        args.truncate(last_non_nil + 1);
    }
}

/// The `(MIN . MAX)` arity of FUNCTION when both ends are fixnums, matching
/// GNU's `FIXNUMP (XCAR (arity)) && FIXNUMP (XCDR (arity))` guard.
fn fixed_arity_of_function(eval: &mut Context, function: Value) -> Option<(usize, usize)> {
    let arity = eval
        .apply(Value::symbol("func-arity"), vec![function])
        .ok()?;
    if !arity.is_cons() {
        return None;
    }
    let min = arity.cons_car().as_fixnum()?;
    let max = arity.cons_cdr().as_fixnum()?;
    Some((min.max(0) as usize, max.max(0) as usize))
}

fn record_call_interactively_command_history(
    eval: &mut Context,
    invocation_function: Value,
    string_code: Option<&crate::heap_types::LispString>,
    call_args: &[Value],
) -> Result<(), Flow> {
    let symbol_mode = eval.symbol_mode();
    let mut recorded: Vec<Value> = match string_code {
        Some(code) => {
            let forms = string_code_history_forms(code, call_args.len());
            call_args
                .iter()
                .enumerate()
                .map(|(index, arg)| {
                    forms
                        .as_ref()
                        .map_or(ArgHistoryForm::ByValue, |forms| forms[index])
                        .record(*arg, symbol_mode)
                })
                .collect()
        }
        _ => {
            let mut args: Vec<Value> = call_args
                .iter()
                .copied()
                .map(|value| quotify_history_arg(value, symbol_mode))
                .collect();
            fix_recorded_command_args(eval, invocation_function, &mut args);
            args
        }
    };

    let mut command = Vec::with_capacity(recorded.len() + 1);
    command.push(invocation_function);
    command.append(&mut recorded);
    let command = Value::list(command);

    CallintLispFunction::AddToHistory.call(
        eval,
        vec![
            Value::symbol("command-history"),
            command,
            Value::NIL,
            Value::T,
        ],
    )?;
    Ok(())
}

pub(crate) fn finish_call_interactively_in_eval(
    eval: &mut Context,
    mut plan: CallInteractivelyPlan,
) -> EvalResult {
    let roots = eval.save_specpdl_roots();
    for value in plan.gc_roots() {
        eval.push_specpdl_root(value);
    }
    let minibuffer_reads_before = eval.interactive_minibuffer_read_count();
    let resolved = resolve_call_interactively_target_and_args_in_eval(eval, &mut plan);
    let (_, call_args) = match resolved {
        Ok(resolved) => resolved,
        Err(error) => {
            eval.restore_specpdl_roots(roots);
            return Err(error);
        }
    };
    let should_record =
        plan.record_flag() || eval.interactive_minibuffer_read_count() != minibuffer_reads_before;
    for value in &call_args {
        eval.push_specpdl_root(*value);
    }
    let result = (|| -> EvalResult {
        if should_record {
            record_call_interactively_command_history(
                eval,
                plan.invocation_function(),
                plan.spec_string_code(),
                &call_args,
            )?;
        }
        // GNU callint.c restores all four saved command variables only after
        // argument acquisition/history recording, immediately before the
        // target function runs (src/callint.c:340-343,796-799).
        let invocation = plan.restore_for_invocation(eval);
        let funcall_args = invocation.into_funcall_args(call_args);
        // GNU's `Qfuncall_interactively`; every command invocation applied
        // this fixed symbol after re-interning its spelling.
        static FUNCALL_INTERACTIVELY: WellKnown = WellKnown::FuncallInteractively;
        eval.apply(Value::symbol(&FUNCALL_INTERACTIVELY), funcall_args)
    })();
    eval.restore_specpdl_roots(roots);
    result
}

pub(crate) fn resolve_call_interactively_target_and_args_in_eval(
    eval: &mut Context,
    plan: &mut CallInteractivelyPlan,
) -> Result<(Value, Vec<Value>), Flow> {
    let func = plan.target_function();
    let call_args = match plan.args_spec() {
        CallInteractivelyArgsSpec::NoArgs => Vec::new(),
        CallInteractivelyArgsSpec::StringCode(code) => interactive_args_from_string_code(
            eval,
            &code,
            CommandInvocationKind::CallInteractively,
            plan.context_mut(),
        )?
        .unwrap_or_default(),
        CallInteractivelyArgsSpec::Form { value, lexical_arg } => {
            eval_interactive_form_value(eval, value, lexical_arg)?
        }
    };
    Ok((func, call_args))
}

#[allow(dead_code, clippy::too_many_arguments)] // explicit split-state compatibility seam
pub(crate) fn resolve_call_interactively_target_and_args_in_state(
    vars: VariableView<'_>,
    dynamic: &mut Vec<OrderedRuntimeBindingMap>,
    buffers: &mut crate::buffer::BufferManagerMut<'_>,
    custom: &crate::emacs_core::custom::CustomManager,
    specpdl: &[crate::emacs_core::eval::SpecBinding],
    plan: &mut CallInteractivelyPlan,
) -> Result<Option<(Value, Vec<Value>)>, Flow> {
    let func = plan.target_function();
    match plan.args_spec() {
        CallInteractivelyArgsSpec::NoArgs => Ok(Some((func, Vec::new()))),
        CallInteractivelyArgsSpec::StringCode(code) => interactive_args_from_string_code_in_state(
            vars,
            dynamic,
            buffers,
            custom,
            specpdl,
            &code,
            CommandInvocationKind::CallInteractively,
            plan.context_mut(),
        )
        .map(|maybe_args| maybe_args.map(|args| (func, args))),
        CallInteractivelyArgsSpec::Form { .. } => Ok(None),
    }
}

pub(crate) fn resolve_call_interactively_target_and_args_in_vm_runtime(
    shared: &mut super::eval::Context,
    plan: &mut CallInteractivelyPlan,
) -> Result<Option<(Value, Vec<Value>)>, Flow> {
    let func = plan.target_function();
    match plan.args_spec() {
        CallInteractivelyArgsSpec::NoArgs => Ok(Some((func, Vec::new()))),
        CallInteractivelyArgsSpec::StringCode(code) => {
            interactive_args_from_string_code_in_vm_runtime(
                shared,
                &code,
                CommandInvocationKind::CallInteractively,
                plan.context_mut(),
            )
            .map(|maybe_args| maybe_args.map(|args| (func, args)))
        }
        CallInteractivelyArgsSpec::Form { value, lexical_arg } => {
            eval_interactive_form_value(shared, value, lexical_arg).map(|args| Some((func, args)))
        }
    }
}

pub(crate) fn resolve_call_interactively_target_and_args_with_vm_fallback(
    shared: &mut super::eval::Context,
    plan: &mut CallInteractivelyPlan,
) -> Result<(Value, Vec<Value>), Flow> {
    if let Some((function, call_args)) =
        resolve_call_interactively_target_and_args_in_vm_runtime(shared, plan)?
    {
        return Ok((function, call_args));
    }

    let roots = shared.save_specpdl_roots();
    let result = resolve_call_interactively_target_and_args_in_eval(shared, plan);
    shared.restore_specpdl_roots(roots);
    result
}

// The one canonical `call-interactively` acquisition table (peer ruling
// 13:1xZ, PC2 shape). The implementation stays here because it binds the
// minibuffer/reader Lisp entries; eval owns the plan and dispatches through
// this descriptor once core installs it at `new_inner`/`from_dump`.
static CANONICAL_CALL_INTERACTIVELY_HOOKS:
    crate::emacs_core::eval::call_interactively::CallInteractivelyHooks =
    crate::emacs_core::eval::call_interactively::CallInteractivelyHooks::new(
        resolve_call_interactively_target_and_args_with_vm_fallback,
    );

/// The one canonical call-interactively acquisition descriptor (published
/// only by the one core boot entry, peer follow-up F2).
pub(crate) fn canonical_call_interactively_hooks()
-> &'static crate::emacs_core::eval::call_interactively::CallInteractivelyHooks {
    &CANONICAL_CALL_INTERACTIVELY_HOOKS
}

/// `(self-insert-command N &optional C)` -- insert character C (or the last
/// typed character) N times.
///
/// Matches GNU Emacs cmds.c `Fself_insert_command`:
///   - arg 1 (N): repeat count (required, fixnum)
///   - arg 2 (C): character to insert (optional; nil → use `last-command-event`)
///     When C is provided and non-nil, `last-command-event` is also set to C.
#[cfg(test)]
pub(crate) fn builtin_self_insert_command(eval: &mut Context, args: &[Value]) -> EvalResult {
    if args.is_empty() || args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("self-insert-command"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    builtin_self_insert_command_2(eval, args[0], args.get(1).copied().unwrap_or(Value::NIL))
}

pub(crate) fn builtin_self_insert_command_2(
    eval: &mut Context,
    n_arg: Value,
    c_arg: Value,
) -> EvalResult {
    // CHECK_FIXNUM (n)
    let repeats = match n_arg.kind() {
        ValueKind::Fixnum(n) => n,
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("fixnump"), n_arg],
            ));
        }
    };
    if repeats < 0 {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Negative repetition argument {}",
                repeats
            ))],
        ));
    }

    // GNU: if (NILP (c)) c = last_command_event; else last_command_event = c;
    let c = if c_arg.is_nil() {
        dynamic_or_global_symbol_value_by_id(eval, LAST_COMMAND_EVENT.id()).unwrap_or(Value::NIL)
    } else {
        eval.assign_by_id(LAST_COMMAND_EVENT.id(), c_arg);
        c_arg
    };

    // GNU cmds.c:Fself_insert_command calls `undo-auto-amalgamate`
    // for `n < 2` (including `n == 0`) so repeated typing groups
    // correctly while still leaving command boundaries for `undo`.
    if repeats < 2 {
        eval.apply(Value::symbol(&UNDO_AUTO_AMALGAMATE), vec![])?;
    }

    // Barf if the key that invoked this was not a character.
    let ch = match c.kind() {
        ValueKind::Fixnum(code) => {
            if let Some(ch) = u32::try_from(code).ok().and_then(char::from_u32) {
                ch
            } else {
                // bitch_at_user — beep/ding
                tracing::warn!("self-insert-command: not a valid character: {}", code);
                return Ok(Value::NIL);
            }
        }
        _ => {
            tracing::warn!(
                "self-insert-command: last-command-event is not a character: {}",
                c
            );
            return Ok(Value::NIL);
        }
    };

    // GNU `internal_self_insert` (cmds.c:344-408) implements overwrite-mode by
    // deleting (and, where a wider char would shift text, padding) the
    // characters that C overwrites, then inserting C.  Compute how many
    // following characters to delete and how many trailing spaces to insert,
    // mirroring GNU exactly, before building the inserted text.
    let overwrite_plan = self_insert_overwrite_plan(eval, ch, repeats)?;
    let chars_to_delete = overwrite_plan.chars_to_delete;
    let spaces_to_insert = overwrite_plan.spaces_to_insert;

    let abbrev = self_insert_expand_abbrev_at_word_boundary(eval, ch)?;
    if abbrev.suppress_self_insert {
        return Ok(Value::NIL);
    }

    let count = crate::emacs_core::alloc::RepeatCount::try_from(repeats).map_err(
        |crate::emacs_core::alloc::RepeatCountError::OutOfRange| {
            crate::emacs_core::alloc::memory_exhausted()
        },
    )?;
    let repeat_count = usize::from(count);
    // GNU internal_self_insert checks string/buffer sizing before insertion;
    // a string allocation failure uses memory-signal-data, not buffer_overflow.
    let length =
        crate::emacs_core::alloc::StringByteLen::repeated(ch.len_utf8(), count, spaces_to_insert)?;
    if chars_to_delete > 0 || spaces_to_insert > 0 || repeat_count > 0 {
        if let Some(current_id) = eval.edit.buffers.current_buffer_id() {
            if chars_to_delete > 0 || spaces_to_insert > 0 {
                let mut text = length.reserved_text()?;
                for _ in 0..repeat_count {
                    text.push(ch);
                }
                for _ in 0..spaces_to_insert {
                    text.push(' ');
                }
                if chars_to_delete > 0 {
                    // GNU `replace_range (PT, PT + chars_to_delete, string)` followed by
                    // `Fforward_char (n)`: replace the overwritten run with the inserted
                    // characters (plus any padding spaces), then move point past the
                    // inserted characters so the cursor lands after C.
                    let (point_pos, accessible_end) = eval
                        .edit
                        .buffers
                        .get(current_id)
                        .map(|b| {
                            (
                                b.point_emacs_byte_pos(),
                                b.accessible_emacs_byte_region().end(),
                            )
                        })
                        .unwrap_or((EmacsBytePos::ZERO, EmacsBytePos::ZERO));
                    let mut del_end = point_pos;
                    for _ in 0..chars_to_delete {
                        if del_end >= accessible_end {
                            break;
                        }
                        match eval
                            .edit
                            .buffers
                            .get(current_id)
                            .and_then(|b| b.char_after_emacs_byte_len(del_end))
                        {
                            Some(len) => del_end = del_end.add_len(len),
                            None => break,
                        }
                    }
                    let start_char = eval
                        .edit
                        .buffers
                        .get(current_id)
                        .map(|b| b.emacs_byte_pos_to_lisp_char_pos(point_pos).as_i64())
                        .unwrap_or(1);
                    let end_char = eval
                        .edit
                        .buffers
                        .get(current_id)
                        .map(|b| b.emacs_byte_pos_to_lisp_char_pos(del_end).as_i64())
                        .unwrap_or(start_char);
                    // delete-region followed by insert reproduces replace_range's net
                    // effect; both route through signal_before/after_change like GNU.
                    // GNU's `replace_range' leaves point at the replacement start and
                    // then `Fforward_char (n)' advances it past the n inserted copies of
                    // C (but not the trailing padding spaces).  neomacs `insert' instead
                    // advances point past the whole inserted string, so set point
                    // explicitly to start + n to match GNU.
                    super::editfns::builtin_delete_region_2(
                        eval,
                        Value::fixnum(start_char),
                        Value::fixnum(end_char),
                    )?;
                    // GNU `internal_self_insert' uses `replace_range (..., inherit=t)'
                    // in overwrite mode (cmds.c), so the replacement inherits text
                    // properties from the surrounding text.
                    eval.apply(
                        Value::symbol(crate::emacs_core::intern::WellKnown::InsertAndInherit),
                        vec![Value::string(text)],
                    )?;
                    eval.apply(
                        Value::symbol(crate::emacs_core::intern::WellKnown::GotoChar),
                        vec![Value::fixnum(start_char + repeats)],
                    )?;
                } else {
                    eval.apply(
                        Value::symbol(crate::emacs_core::intern::WellKnown::InsertAndInherit),
                        vec![Value::string(text)],
                    )?;
                }
            } else {
                // GNU `internal_self_insert` (`src/cmds.c:464-475`) encodes directly
                // onto the stack and calls `insert_and_inherit` with zero GC/heap
                // string allocations and no Lisp symbol dispatch.
                neovm_edit::emacs_core::buffer::insert_repeated_char_and_inherit(
                    eval,
                    ch as u32,
                    repeat_count,
                )?;
            }
        } else {
            tracing::warn!("self-insert-command: no current buffer");
        }
    }
    let mut auto_filled = false;
    if !dynamic_or_global_symbol_value_by_id(eval, *AUTO_FILL_FUNCTION)
        .unwrap_or(Value::NIL)
        .is_nil()
        && self_insert_should_auto_fill(eval, ch)
    {
        // GNU `internal_self_insert' (src/cmds.c:484-494) straddles the filler
        // call with a one-character point step when the self-inserted character
        // was a newline: the filler has to see the line the newline just
        // terminated, not the empty line it opened.
        let straddle = NewlineFillStraddle::for_self_inserted_char(ch);
        straddle.step(eval, NewlineFillStep::BeforeFill)?;
        let auto_fill_result = eval.apply(
            Value::symbol(crate::emacs_core::intern::WellKnown::InternalAutoFill),
            vec![],
        )?;
        straddle.step(eval, NewlineFillStep::AfterFill)?;
        auto_filled = !auto_fill_result.is_nil();
    }
    // GNU `internal_self_insert` (`src/cmds.c:498`) calls `run_hook (Qpost_self_insert_hook)`
    // directly, returning immediately with zero allocation when the hook is nil.
    let post_hook_sym = neovm_edit::emacs_core::edit_host::EditHost::hook_symbol_by_id(
        eval,
        crate::emacs_core::intern::WellKnown::PostSelfInsertHook.id(),
    );
    if let Some(post_hook_value) =
        neovm_edit::emacs_core::edit_host::EditHost::hook_value_by_id(eval, post_hook_sym)
        && !post_hook_value.is_nil()
    {
        crate::emacs_core::hook_runtime::run_hook_value(
            eval,
            post_hook_sym,
            post_hook_value,
            &[],
            true,
        )?;
    }
    // GNU `internal_self_insert` (`src/cmds.c:297-299, 407, 439-440, 493-494`)
    // returns `hairy == 2` whenever overwrite-mode ran at `PT < ZV`, abbrev
    // expansion modified the buffer, or `internal-auto-fill` returned non-nil,
    // which clears `undo-auto--this-command-amalgamating`.
    let undo_boundary = if overwrite_plan.active || abbrev.expanded || auto_filled {
        SelfInsertUndoBoundary::BreakAmalgamating
    } else {
        SelfInsertUndoBoundary::KeepAmalgamating
    };
    if undo_boundary == SelfInsertUndoBoundary::BreakAmalgamating {
        eval.assign_by_id(
            crate::emacs_core::intern::WellKnown::UndoAutoThisCommandAmalgamating.id(),
            Value::NIL,
        );
    }
    // GNU `Fself_insert_command` (`src/cmds.c:300`) hides the mouse pointer
    // on the selected graphical frame when `make-pointer-invisible` is non-nil.
    eval.make_selected_frame_pointer_invisible();
    Ok(Value::NIL)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelfInsertUndoBoundary {
    KeepAmalgamating,
    BreakAmalgamating,
}

#[derive(Clone, Copy, Debug, Default)]
struct SelfInsertOverwritePlan {
    active: bool,
    chars_to_delete: usize,
    spaces_to_insert: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct SelfInsertAbbrevOutcome {
    expanded: bool,
    suppress_self_insert: bool,
}

/// Apply GNU `internal_self_insert`'s abbrev boundary policy before inserting
/// the triggering character.  Keeping the syntax check here makes direct
/// calls, keyboard macros, and the interactive command loop share one path.
fn self_insert_expand_abbrev_at_word_boundary(
    eval: &mut Context,
    inserted: char,
) -> Result<SelfInsertAbbrevOutcome, Flow> {
    if dynamic_or_global_symbol_value_by_id(eval, ABBREV_MODE.id())
        .is_none_or(|value| value.is_nil())
    {
        return Ok(SelfInsertAbbrevOutcome::default());
    }

    let should_expand = eval
        .edit
        .buffers
        .current_buffer_id()
        .and_then(|buffer_id| eval.edit.buffers.get(buffer_id))
        .is_some_and(|buffer| {
            // GNU `internal_self_insert` (`src/cmds.c:414`) skips abbrev
            // expansion when `BVAR (current_buffer, read_only)` is non-nil.
            if buffer.get_read_only() {
                return false;
            }
            let syntax = super::syntax::SyntaxTable::for_buffer(buffer);
            let point = buffer.point_emacs_byte_pos();
            point > buffer.accessible_emacs_byte_region().start()
                && syntax.char_syntax(inserted) != super::syntax::SyntaxClass::Word
                && buffer
                    .char_before_emacs_byte_pos(point)
                    .is_some_and(|previous| {
                        syntax.char_syntax(previous) == super::syntax::SyntaxClass::Word
                    })
        });
    if !should_expand {
        return Ok(SelfInsertAbbrevOutcome::default());
    }

    let expanded = eval.apply(Value::symbol(&EXPAND_ABBREV), vec![])?;
    if expanded.is_nil() {
        return Ok(SelfInsertAbbrevOutcome::default());
    }

    let symbol_mode = eval.symbol_mode();
    let suppress_self_insert = match symbol_mode.unwrap(expanded).kind() {
        ValueKind::Symbol(abbrev_symbol) => eval
            .obarray()
            .symbol_function_id(abbrev_symbol)
            .and_then(|hook| match symbol_mode.unwrap(hook).kind() {
                ValueKind::Symbol(hook_symbol) => eval
                    .obarray()
                    .get_property_id(hook_symbol, NO_SELF_INSERT.id()),
                _ => None,
            })
            .is_some_and(|property| property.is_truthy()),
        _ => false,
    };

    Ok(SelfInsertAbbrevOutcome {
        expanded: true,
        suppress_self_insert,
    })
}

/// Port of the overwrite-mode block of GNU `internal_self_insert` (cmds.c).
///
/// Returns `(chars_to_delete, spaces_to_insert)` describing how many following
/// characters C overwrites and how many trailing spaces are needed to keep the
/// remaining text from shifting.  Returns `(0, 0)` when not in overwrite mode,
/// at end of buffer, or for the special cases (newline) GNU leaves alone, in
/// which case the caller inserts C normally.
fn self_insert_overwrite_plan(
    eval: &mut Context,
    c: char,
    n: i64,
) -> Result<SelfInsertOverwritePlan, Flow> {
    // overwrite = BVAR (current_buffer, overwrite_mode)
    let overwrite = eval
        .eval_symbol_by_id(OVERWRITE_MODE.id())
        .unwrap_or(Value::NIL);
    if overwrite.is_nil() {
        return Ok(SelfInsertOverwritePlan::default());
    }
    let Some(current_id) = eval.edit.buffers.current_buffer_id() else {
        return Ok(SelfInsertOverwritePlan::default());
    };
    // Require PT < ZV (there must be a character to overwrite).
    let (point_pos, accessible_end, c2) = {
        let Some(buf) = eval.edit.buffers.get(current_id) else {
            return Ok(SelfInsertOverwritePlan::default());
        };
        let pt = buf.point_emacs_byte_pos();
        let zv = buf.accessible_emacs_byte_region().end();
        let c2 = buf.char_after_emacs_byte_pos(pt);
        (pt, zv, c2)
    };
    if point_pos >= accessible_end {
        return Ok(SelfInsertOverwritePlan::default());
    }
    let Some(c2) = c2 else {
        return Ok(SelfInsertOverwritePlan::default());
    };

    let active_noop = SelfInsertOverwritePlan {
        active: true,
        chars_to_delete: 0,
        spaces_to_insert: 0,
    };

    let binary = overwrite == Value::symbol(&OVERWRITE_MODE_BINARY);
    if binary {
        // chars_to_delete = min (n, PTRDIFF_MAX)
        return Ok(SelfInsertOverwritePlan {
            active: true,
            chars_to_delete: n.max(0) as usize,
            spaces_to_insert: 0,
        });
    }

    // Textual overwrite: newlines are inserted in the usual way.
    if c == '\n' || c2 == '\n' {
        return Ok(active_noop);
    }

    // cwidth = char-width (c); a zero-width char is inserted normally.
    let cwidth = eval
        .apply(Value::symbol("char-width"), vec![Value::fixnum(c as i64)])?
        .as_fixnum()
        .unwrap_or(0);
    if cwidth == 0 {
        return Ok(active_noop);
    }

    // pos = PT; curcol = current_column (); target_clm = curcol + n*cwidth.
    let curcol = eval
        .apply(Value::symbol("current-column"), vec![])?
        .as_fixnum()
        .unwrap_or(0);
    let target_clm = curcol + n * cwidth;

    // actual_clm = move-to-column (target_clm); this moves point.
    let actual_clm = eval
        .apply(
            Value::symbol("move-to-column"),
            vec![Value::fixnum(target_clm)],
        )?
        .as_fixnum()
        .unwrap_or(target_clm);

    // chars_to_delete = PT - pos (characters between the original point and the
    // column-target point).
    let (new_point, prev_is_tab) = {
        let Some(buf) = eval.edit.buffers.get(current_id) else {
            return Ok(active_noop);
        };
        let np = buf.point_emacs_byte_pos();
        // The character immediately before the new point (used only when we
        // overshoot the target column, e.g. landing inside a tab).
        let prev_is_tab = buf
            .char_before_emacs_byte_len(np)
            .map(|len| np.saturating_sub_len(len))
            .and_then(|prev| buf.char_after_emacs_byte_pos(prev))
            .map(|ch| ch == '\t')
            .unwrap_or(false);
        (np, prev_is_tab)
    };
    let mut chars_to_delete = byte_pos_char_distance(eval, current_id, point_pos, new_point);
    let mut spaces_to_insert = 0usize;

    if actual_clm > target_clm {
        // We will delete too many columns.  Keep a trailing tab whole, else
        // fill with spaces so the remaining text won't shift.
        if prev_is_tab {
            chars_to_delete = chars_to_delete.saturating_sub(1);
        } else {
            spaces_to_insert = (actual_clm - target_clm).max(0) as usize;
        }
    }

    // SET_PT (pos): restore point to where the cursor was before the trial move.
    let start_char = eval
        .edit
        .buffers
        .get(current_id)
        .map(|b| b.emacs_byte_pos_to_lisp_char_pos(point_pos).as_i64())
        .unwrap_or(1);
    eval.edit
        .buffers
        .goto_buffer_emacs_byte_pos(current_id, point_pos);
    let _ = start_char;

    Ok(SelfInsertOverwritePlan {
        active: true,
        chars_to_delete,
        spaces_to_insert,
    })
}

/// Number of characters between two byte positions in BUF (BEG <= END).
fn byte_pos_char_distance(
    eval: &Context,
    buf_id: crate::buffer::BufferId,
    beg: EmacsBytePos,
    end: EmacsBytePos,
) -> usize {
    let Some(buf) = eval.edit.buffers.get(buf_id) else {
        return 0;
    };
    let beg_char = buf.emacs_byte_pos_to_lisp_char_pos(beg).as_i64();
    let end_char = buf.emacs_byte_pos_to_lisp_char_pos(end).as_i64();
    (end_char - beg_char).max(0) as usize
}

/// Whether a self-inserted character needs GNU's newline point straddle around
/// `internal-auto-fill' (`internal_self_insert', src/cmds.c:484-492).  Making
/// this a value rather than an `if ch == '\n'` at each of the two call sites
/// keeps the two halves of the straddle from drifting apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewlineFillStraddle {
    /// Not a newline: point already sits where GNU wants the filler to see it.
    NotNeeded,
    /// A newline: point steps back over it before filling, forward after.
    Needed,
}

/// Which side of the `internal-auto-fill' call a straddle step happens on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewlineFillStep {
    BeforeFill,
    AfterFill,
}

impl NewlineFillStraddle {
    fn for_self_inserted_char(ch: char) -> Self {
        if ch == '\n' {
            Self::Needed
        } else {
            Self::NotNeeded
        }
    }

    /// GNU's `SET_PT_BOTH (PT - 1, PT_BYTE - 1)` before the filler and
    /// `SET_PT_BOTH (PT + 1, PT_BYTE + 1)` after it.  GNU guards only the
    /// forward step, with `PT < ZV`, because a strange `auto-fill-function' may
    /// have left point at the end of the buffer.
    fn step(self, eval: &mut Context, step: NewlineFillStep) -> Result<(), Flow> {
        if self == Self::NotNeeded {
            return Ok(());
        }
        let Some(buffer) = eval
            .edit
            .buffers
            .current_buffer_id()
            .and_then(|buffer_id| eval.edit.buffers.get(buffer_id))
        else {
            return Ok(());
        };
        let point = buffer.point_lisp_char_pos().as_i64();
        let point_min = buffer.point_min_lisp_char_pos().as_i64();
        let point_max = buffer.point_max_lisp_char_pos().as_i64();
        let target = match step {
            NewlineFillStep::BeforeFill if point > point_min => point - 1,
            NewlineFillStep::AfterFill if point < point_max => point + 1,
            _ => return Ok(()),
        };
        eval.apply(
            Value::symbol(crate::emacs_core::intern::WellKnown::GotoChar),
            vec![Value::fixnum(target)],
        )?;
        Ok(())
    }
}

fn self_insert_should_auto_fill(eval: &Context, ch: char) -> bool {
    let Some(auto_fill_chars) = eval
        .eval_symbol_by_id(crate::emacs_core::intern::WellKnown::AutoFillChars.id())
        .ok()
    else {
        return ch == ' ' || ch == '\n';
    };
    if crate::emacs_core::chartable::is_char_table(&auto_fill_chars) {
        return crate::emacs_core::chartable::ct_lookup_with_symbols(
            &auto_fill_chars,
            ch as i64,
            eval.symbol_mode(),
        )
        .map(|value| !value.is_nil())
        .unwrap_or(false);
    }
    ch == ' ' || ch == '\n'
}

/// `(keyboard-quit)` -- cancel the current command sequence.
/// `(key-binding KEY &optional ACCEPT-DEFAULTS NO-REMAP POSITION)`
/// Return the binding for KEY in the current keymaps.
pub fn builtin_key_binding(eval: &mut Context, args: &[Value]) -> EvalResult {
    builtin_key_binding_impl(eval, args)
}

pub(crate) fn builtin_key_binding_impl(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("key-binding", &args, 1)?;
    expect_max_args("key-binding", &args, 4)?;
    // GNU `Fkey_binding` (`src/keymap.c`) validates POSITION before
    // checking the key designator: an out-of-range integer position
    // signals `(args-out-of-range BUFFER POS)` even if the key arg is
    // garbage. Mirror that early-exit so we don't shadow the position
    // error with a `wrong-type-argument arrayp` from
    // keymap_events_from_designator below.
    if let Some(position) = args.get(3)
        && let ValueKind::Fixnum(pos_int) = position.kind()
        && let Some(buf_id) = ctx.edit.buffers.current_buffer_id()
        && let Some(buf) = ctx.edit.buffers.get(buf_id)
    {
        // Lisp positions are 1-based character positions, so
        // valid range is `[char_min + 1, char_max + 1]`.
        let lisp_min = buf.point_min_lisp_char_pos().as_i64();
        let lisp_max = buf.point_max_lisp_char_pos().as_i64();
        if pos_int < lisp_min || pos_int > lisp_max {
            let buffer_value = Value::make_buffer(buf_id);
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![buffer_value, *position],
            ));
        }
    }
    let string_designator = args[0].is_string();
    let no_remap = args.get(2).is_some_and(|v| v.is_truthy());
    let events = match super::kbd::keymap_events_from_designator(&args[0]) {
        Ok(events) => events,
        Err(super::kbd::KeyDesignatorError::WrongType(other)) => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("arrayp"), other],
            ));
        }
        Err(super::kbd::KeyDesignatorError::Parse(_)) => {
            return Ok(Value::NIL);
        }
    };
    if events.is_empty() {
        if !string_designator {
            return Ok(Value::NIL);
        }
        let active_maps =
            current_active_maps_for_position(ctx, OverridingMapPolicy::Obey, args.get(3))?;
        return Ok(Value::list(active_maps));
    }

    let default_binding_mode = DefaultBindingMode::from(args.get(1).is_some_and(|v| v.is_truthy()));
    Ok(
        resolve_active_key_binding(ctx, &events, default_binding_mode, no_remap, args.get(3))?
            .binding,
    )
}

/// `(minor-mode-key-binding KEY &optional ACCEPT-DEFAULTS)`
/// Look up KEY in active minor mode keymaps.
pub(crate) fn builtin_minor_mode_key_binding(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("minor-mode-key-binding", &args, 1)?;
    expect_max_args("minor-mode-key-binding", &args, 2)?;
    let accept_default = args.get(1).is_some_and(|v| v.is_truthy());
    // Emacs returns nil (not a type error) for non-array key designators here.
    let events = match super::kbd::keymap_events_from_designator(&args[0]) {
        Ok(events) => events,
        Err(_) => return Ok(Value::NIL),
    };
    minor_mode_key_binding_in_context_runtime(eval, &events, accept_default)
}

/// DEFINITION's non-nil `:advertised-binding` property, GNU's
/// `Fget (definition, QCadvertised_binding)` (keymap.c:2672).
///
/// A property whose value is nil is indistinguishable from an absent one in
/// GNU, whose guard is `!NILP (tem = Fget (...))`; both answer `None` here.
fn where_is_advertised_binding_property(
    obarray: &Obarray,
    definition: Value,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    let name = definition.as_symbol_name(symbol_mode)?;
    obarray
        .get_property(name, ":advertised-binding")
        .filter(|property| !property.is_nil())
}

/// The candidate key sequences GNU offers to `shadow_lookup`, in GNU's order.
///
/// GNU walks the property as a DOTTED chain rather than as a list: every
/// `CONSP` car in turn, and then whatever the chain ends in
/// (keymap.c:2677-2683 -- `while (CONSP (tem)) ... XCAR (tem) ... tem = XCDR
/// (tem);` followed by one more check on `tem` itself).  Two consequences fall
/// straight out of that shape rather than needing special cases:
///
/// * a property that is not a list -- the usual `[?\C- ]` -- is its own only
///   candidate, and
/// * a proper LIST that matches nothing ends by offering `nil`, which is not
///   an array, which is why GNU signals `(wrong-type-argument arrayp nil)`
///   there instead of falling back to the reverse search.  Measured, not
///   inferred: GNU 31.0.90 signals exactly that.
fn where_is_advertised_binding_candidates(property: Value) -> impl Iterator<Item = Value> {
    let mut cursor = Some(property);
    std::iter::from_fn(move || {
        let value = cursor?;
        if value.is_cons() {
            cursor = Some(value.cons_cdr());
            Some(value.cons_car())
        } else {
            cursor = None;
            Some(value)
        }
    })
}

/// The first advertised sequence that still resolves to DEFINITION, or `None`
/// to fall through to the reverse search.
///
/// GNU verifies each candidate with `shadow_lookup (keymaps, KEY, Qnil, 0)`
/// and compares with `EQ` (keymap.c:2678), so an advertised key that has since
/// been rebound -- or that was never DEFINITION's -- is simply ignored.  A
/// too-long sequence makes `lookup-key` answer a fixnum, which `shadow_lookup`
/// maps to nil (keymap.c:2470) and which therefore cannot match.
fn where_is_advertised_binding_sequence(
    eval: &mut Context,
    keymaps: &[Value],
    property: Value,
    definition: Value,
) -> Result<Option<Value>, Flow> {
    let symbol_mode = eval.symbol_mode();
    for candidate in where_is_advertised_binding_candidates(property) {
        // GNU reaches `Flookup_key`'s `CHECK_VECTOR_OR_STRING` here, so a
        // candidate that is not a key sequence SIGNALS rather than being
        // skipped -- including the nil that ends an exhausted proper list.
        let events =
            crate::emacs_core::builtins::keymaps::expect_key_events(&candidate, symbol_mode)?;
        let found = lookup_key_in_keymaps_in_obarray_runtime(eval, keymaps, &events, false)?;
        if !found.is_fixnum()
            && eq_value_swp(&found, &definition, symbol_mode == SymbolMode::Positioned)
        {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// GNU's "filter out non key events" test (keymap.c:2745-2750): a ONE-element
/// sequence naming a symbol whose `non-key-event` property is non-nil.
///
/// `lisp/keymap.el:798`'s `make-non-key-event` sets that property, and
/// `lisp/term/ns-win.el:177-179` uses it for events like `ns-power-off` that
/// the system delivers through a keymap but that no user can type.  Reporting
/// one as a binding would tell the user to press a key that does not exist.
fn where_is_sequence_is_non_key_event(
    obarray: &Obarray,
    sequence: &[Value],
    symbol_mode: SymbolMode,
) -> bool {
    let [event] = sequence else {
        return false;
    };
    let Some(name) = event.as_symbol_name(symbol_mode) else {
        return false;
    };
    obarray
        .get_property(name, "non-key-event")
        .is_some_and(|value| !value.is_nil())
}

/// `(where-is-internal DEFINITION &optional KEYMAP FIRSTONLY NOINDIRECT NO-REMAP)`
/// Return list of key sequences that invoke DEFINITION.
pub fn builtin_where_is_internal(eval: &mut Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_min_args("where-is-internal", &args, 1)?;
    expect_max_args("where-is-internal", &args, 5)?;

    // GNU `Fwhere_is_internal` parses `Vwhere_is_preferred_modifier` into its
    // C-side mask exactly once, before keymap discovery or menu-item filters
    // can run Lisp.  Carry the typed snapshot through candidate selection so
    // its identity and timing cannot drift into the inner sequence loop.
    let preferred_modifier = WhereIsPreferredModifier::snapshot(
        eval.variables(),
        eval.edit.buffers.current_buffer(),
        symbol_mode,
    );
    let mut definition = args[0];
    let first_only = args.get(2).is_some_and(|v| !v.is_nil());
    let first_only_non_ascii = args
        .get(2)
        .and_then(|value| value.as_symbol_name(symbol_mode))
        .is_some_and(|name| name == "non-ascii");
    let prefer_single_binding = first_only && !first_only_non_ascii;
    let no_menu_bindings = prefer_single_binding;
    // 4th arg NOINDIRECT: when non-nil, don't extract the command out of a
    // menu-item / `(STRING . DEFN)` wrapper before matching (GNU
    // `where_is_internal_1`: `if (!noindirect) binding = get_keyelt (binding, 0)`).
    let noindirect = args.get(3).is_some_and(|v| v.is_truthy());
    let no_remap = args.get(4).is_some_and(|v| v.is_truthy());

    let keymaps = where_is_keymaps_in_context(eval, args.get(1))?;
    if args.get(1).is_none() && keymaps.is_empty() {
        return Ok(Value::NIL);
    }

    // Root `keymaps` and `definition` across the entire `where-is-internal`
    // body without allocating a holder cons list (N1 / r3-L1): the autoloaded
    // remap lookup (and later `shadow_lookup`) can execute Lisp that swaps out
    // buffer local maps or mutates `minor-mode-map-alist` and triggers GC while
    // `keymaps` stays live in this Rust `Vec<Value>`.
    let root_scope = eval.save_specpdl_roots();
    if definition.is_heap_object() {
        eval.push_specpdl_root(definition);
    }
    for map in &keymaps {
        if map.is_heap_object() {
            eval.push_specpdl_root(*map);
        }
    }
    let where_is_result = (|| -> EvalResult {
        // Mirror GNU `Fwhere_is_internal` (`src/keymap.c:2652`): GNU calls
        // `Fcommand_remapping (definition, Qnil, keymaps)` unconditionally before
        // checking `no_remap`, which goes through `Flookup_key` (autoload=1) and
        // therefore loads any `(autoload ... keymap)` composed members before the
        // reverse scan runs. When the GNU `where_is_cache` mode is active
        // (`no_menu_bindings && !noindirect`), reuse the cached
        // `has_unloaded_autoload_member` flag stored on `WhereIsReverseIndex`
        // (invalidated by `define-key`, `set-keymap-parent`, keymap-autoload
        // function-cell mutations, and other-mode `where-is` flushes) so cached
        // per-candidate M-x queries avoid remap spine walks (paying only the
        // active-keymap list equality check).
        if let Some(command_name) = command_remapping_command_name(&definition, symbol_mode) {
            let indexed_mode = no_menu_bindings && !noindirect && symbol_mode == SymbolMode::Bare;
            let cached_hit = if indexed_mode {
                eval.interactive()
                    .cached_where_is_reverse_index(&keymaps)
                    .map(|index| {
                        (
                            index.has_unloaded_autoload_member(),
                            index.remapping_for(command_name),
                        )
                    })
            } else {
                None
            };
            match cached_hit {
                Some((false, remapping)) => {
                    if !no_remap {
                        #[cfg(test)]
                        eval.interactive_mut()
                            .note_where_is_reverse_index_remapping_lookup();
                        if let Some(target) = remapping.filter(|target| !target.is_nil()) {
                            definition = target;
                            eval.push_specpdl_root(definition);
                        }
                    }
                }
                Some((true, _)) => {
                    #[cfg(test)]
                    eval.interactive_mut().note_where_is_remap_probe();
                    let km_epoch_before = keymap_mutation_epoch();
                    let fn_epoch_before = eval.obarray().function_epoch();
                    let target =
                        command_remapping_lookup_in_keymaps_autoload(eval, &keymaps, command_name)?;
                    // Only flush the reverse index if the autoload lookup
                    // actually mutated a keymap or function cell (r5-L1); an
                    // unreachable autoload parent behind an explicit `(remap)`
                    // binding leaves the index valid and avoids quadratic
                    // rebuilds on every M-x query.
                    if keymap_mutation_epoch() != km_epoch_before
                        || eval.obarray().function_epoch() != fn_epoch_before
                    {
                        eval.interactive_mut().clear_where_is_reverse_index();
                    }
                    if !no_remap && let Some(target) = target.filter(|target| !target.is_nil()) {
                        definition = target;
                        eval.push_specpdl_root(definition);
                    }
                }
                None => {
                    #[cfg(test)]
                    eval.interactive_mut().note_where_is_remap_probe();
                    match probe_command_remapping_in_keymaps_in_obarray(
                        &keymaps,
                        command_name,
                        Some(eval.obarray()),
                        symbol_mode,
                    ) {
                        CommandRemappingProbe::NeedsAutoload => {
                            let target = command_remapping_lookup_in_keymaps_autoload(
                                eval,
                                &keymaps,
                                command_name,
                            )?;
                            eval.interactive_mut().clear_where_is_reverse_index();
                            if !no_remap
                                && let Some(target) = target.filter(|target| !target.is_nil())
                            {
                                definition = target;
                                eval.push_specpdl_root(definition);
                            }
                        }
                        CommandRemappingProbe::Found(raw) => {
                            if !no_remap {
                                let target = if indexed_mode {
                                    where_is_indexed_command_remapping(eval, &keymaps, command_name)
                                } else {
                                    Some(command_remapping_normalize_target(raw, symbol_mode))
                                };
                                if let Some(target) = target.filter(|target| !target.is_nil()) {
                                    definition = target;
                                    eval.push_specpdl_root(definition);
                                }
                            }
                        }
                        CommandRemappingProbe::NotFound => {
                            if !no_remap && indexed_mode {
                                if let Some(target) =
                                    where_is_indexed_command_remapping(eval, &keymaps, command_name)
                                        .filter(|target| !target.is_nil())
                                {
                                    definition = target;
                                    eval.push_specpdl_root(definition);
                                }
                            }
                        }
                    }
                }
            }
        }

        // GNU `Fwhere_is_internal` answers from the symbol's `:advertised-binding`
        // property before it ever runs the reverse search, whenever FIRSTONLY is
        // non-nil (keymap.c:2669-2684).  This is what decides how a command is
        // NAMED to the user: `lisp/bindings.el:1331-1334` binds `set-mark-command`
        // to BOTH `C-@` (ASCII NUL, 0) and `C-SPC` (32 with the 2**26 control bit,
        // 67108896) and advertises the second, so GNU renders
        // `\\[set-mark-command]` as `C-SPC` while a port without this block
        // renders `C-@`.
        //
        // Placement matters: it sits AFTER the remap substitution above, so the
        // property consulted is the remap TARGET's.
        let advertised = if first_only && definition.is_symbol(symbol_mode) {
            where_is_advertised_binding_property(eval.obarray(), definition, symbol_mode)
        } else {
            None
        };
        if let Some(property) = advertised
            && let Some(sequence) =
                where_is_advertised_binding_sequence(eval, &keymaps, property, definition)?
        {
            return Ok(sequence);
        }

        // Collect the raw candidate sequences (longest-to-shortest, possibly
        // including raw `[remap COMMAND]` pseudo-keys, matching GNU's
        // `where_is_internal`). Root any heap events (such as freshly allocated
        // char-table `(FROM . TO)` range conses) before shadow lookups run so
        // menu-item `:filter` / autoload GC cannot collect pending candidates
        // stored in Rust `Vec`s (`work`, `remapped_sequences`, `found`,
        // `first_unshadowed`; r3-L2).
        let sequences =
            where_is_raw_sequences(eval, &keymaps, definition, no_menu_bindings, noindirect);
        for seq in &sequences {
            for ev in seq {
                if ev.is_heap_object() {
                    eval.push_specpdl_root(*ev);
                }
            }
        }

        // Now mirror `Fwhere_is_internal`'s post-processing: expand `[remap COMMAND]`
        // pseudo-keys into the real key sequences that run COMMAND, and never leak
        // the raw pseudo-key into the result.  Remapped sequences are processed
        // after the non-remapped ones, since non-remapped bindings are preferred.
        let mut found: Vec<Vec<Value>> = Vec::new();
        // Membership shadow for `found`: Value's Hash follows `equal`, so the
        // set replaces a linear deep-equal scan per candidate sequence.
        let mut found_set: std::collections::HashSet<Vec<Value>> = std::collections::HashSet::new();
        let mut remapped_sequences: Vec<Vec<Value>> = Vec::new();
        let mut work: std::collections::VecDeque<Vec<Value>> = sequences.into();
        let mut remapped = false;
        // GNU's `sequence` at the moment of its `firstonly = non-ascii` early
        // return: the first candidate that survived `shadow_lookup`, filtered or
        // not.
        let mut first_unshadowed: Option<Vec<Value>> = None;
        loop {
            if work.is_empty() {
                if remapped {
                    break;
                }
                // Switch over to the sequences discovered via remapping.
                work = std::mem::take(&mut remapped_sequences).into();
                remapped = true;
                continue;
            }
            let sequence = work.pop_front().expect("work checked non-empty just above");

            // If this is a `[remap COMMAND]` pseudo-key, replace it with the key
            // sequences that actually run COMMAND (unless NO-REMAP suppresses it).
            if !no_remap
                && !remapped
                && let Some(function) = where_is_remap_pseudo_key_command(&sequence, symbol_mode)
            {
                let mut seqs =
                    where_is_raw_sequences(eval, &keymaps, function, no_menu_bindings, noindirect);
                for seq in &seqs {
                    for ev in seq {
                        if ev.is_heap_object() {
                            eval.push_specpdl_root(*ev);
                        }
                    }
                }
                // `collect_where_is_sequences_value` already returns sequences
                // in the public `where-is-internal` order.  GNU reverses here
                // because its lower-level `where_is_internal` helper returns
                // the internal cons order; reversing here would make later
                // global bindings outrank earlier active maps.
                seqs.append(&mut remapped_sequences);
                remapped_sequences = seqs;
                continue;
            }

            // GNU `Fwhere_is_internal` verifies every reverse-lookup candidate
            // through `shadow_lookup`, which calls `lookup-key` with autoloading
            // enabled.  Besides rejecting bindings shadowed by a higher-precedence
            // map, this evaluates `menu-item :filter` properties.  A conditional
            // binding whose filter returns nil must therefore not be advertised by
            // `substitute-command-keys`.
            let visible_binding =
                lookup_key_in_keymaps_in_obarray_runtime(eval, &keymaps, &sequence, false)?;
            // GNU `shadow_lookup` (`src/keymap.c:2470-2471`): a non-negative
            // fixnum from `lookup-key` means `key` is too long / undefined and
            // normalizes to `nil`.
            let visible_binding = if visible_binding.as_fixnum().is_some_and(|n| n >= 0) {
                Value::NIL
            } else {
                visible_binding
            };
            let visible_binding =
                if remapped && !visible_binding.is_nil() && !visible_binding.is_fixnum() {
                    key_binding_apply_remap_in_active_maps(eval, &keymaps, visible_binding, false)?
                } else {
                    visible_binding
                };
            let indirection = WhereIsIndirection::from_noindirect(noindirect);
            if !binding_matches_definition(&visible_binding, &definition, indirection, symbol_mode)
            {
                continue;
            }

            let sequence = metize_key_sequence(&sequence);
            // GNU records the first unshadowed match before any filtering, because
            // its `firstonly = non-ascii` early return (keymap.c:2756-2757) sits
            // OUTSIDE the `non-key-event` filter below and hands back whatever it
            // is looking at.  Measured: with a `non-key-event` binding as the only
            // one, GNU answers nil for FIRSTONLY t and `[SYM]` for `non-ascii`.
            if first_unshadowed.is_none() {
                first_unshadowed = Some(sequence.clone());
            }
            // "Filter out non key events" (keymap.c:2745-2750): a one-element
            // sequence naming a symbol with a non-nil `non-key-event` property is
            // a signal delivered through the keymap (`lisp/keymap.el:798`'s
            // `make-non-key-event`, used by `term/ns-win.el` for `ns-power-off`
            // and friends), not something a user can type, so it must never be
            // reported as a way to run the command.
            if where_is_sequence_is_non_key_event(eval.obarray(), &sequence, symbol_mode) {
                continue;
            }
            if found_set.insert(sequence.clone()) {
                found.push(sequence);
            }
        }

        if first_only
            && first_only_non_ascii
            && let Some(sequence) = first_unshadowed
        {
            return Ok(Value::vector(sequence));
        }

        if found.is_empty() {
            return Ok(Value::NIL);
        }

        if first_only {
            // Convert Vec<Value> events to a vector value
            if prefer_single_binding {
                return Ok(Value::vector(
                    select_where_is_preferred_sequence(preferred_modifier, &found).clone(),
                ));
            }
            return Ok(Value::vector(found[0].clone()));
        }
        let out: Vec<Value> = found.iter().map(|seq| Value::vector(seq.clone())).collect();
        Ok(Value::list(out))
    })();
    eval.restore_specpdl_roots(root_scope);
    where_is_result
}

/// Collapse an internal `ESC`-prefixed key sequence into GNU's meta-bit form:
/// the `meta-prefix-char` (ESC, 27) immediately followed by a character event is
/// replaced by that character with the meta modifier set (dropping the ESC),
/// mirroring GNU `where_is_internal`'s `is_metized` handling. So `[27 120]`
/// (ESC x) becomes `[134217848]` (M-x) -- the same collapse GNU applies to both
/// `M-x` and explicitly-bound `ESC x` sequences in the where-is result.
fn metize_key_sequence(seq: &[Value]) -> Vec<Value> {
    let mut out = Vec::with_capacity(seq.len());
    let mut i = 0;
    while i < seq.len() {
        if i + 1 < seq.len()
            && seq[i].as_fixnum() == Some(27)
            && let Some(next) = seq[i + 1].as_fixnum()
            && next & KEY_CHAR_META == 0
        {
            out.push(Value::fixnum(next | KEY_CHAR_META));
            i += 2;
            continue;
        }
        out.push(seq[i]);
        i += 1;
    }
    out
}

/// If `sequence` is a raw `[remap COMMAND]` pseudo-key (a 2-element key
/// sequence whose first event is the `remap` symbol and whose second event is a
/// command symbol), return COMMAND.  This mirrors GNU's check in
/// `Fwhere_is_internal`:
/// `VECTORP (sequence) && ASIZE (sequence) == 2 && EQ (AREF (sequence, 0), Qremap)`.
fn where_is_remap_pseudo_key_command(sequence: &[Value], symbol_mode: SymbolMode) -> Option<Value> {
    if sequence.len() != 2 {
        return None;
    }
    if !KeymapMarker::Remap.is_value(sequence[0], symbol_mode) {
        return None;
    }
    let command = sequence[1];
    if command.as_symbol_id(symbol_mode).is_some() {
        Some(command)
    } else {
        None
    }
}

/// `(this-command-keys)` -> string of keys that invoked current command.
pub(crate) fn builtin_this_command_keys(eval: &mut Context, args: &[Value]) -> EvalResult {
    builtin_this_command_keys_impl(eval.read_command_keys(), args)
}

pub(crate) fn builtin_this_command_keys_impl(
    read_command_keys: &[Value],
    args: &[Value],
) -> EvalResult {
    expect_args("this-command-keys", &args, 0)?;
    if !read_command_keys.is_empty() {
        return Ok(make_event_array_value(read_command_keys));
    }
    Ok(Value::string(""))
}

/// `(this-command-keys-vector)` -> vector of keys that invoked current command.
pub(crate) fn builtin_this_command_keys_vector(eval: &mut Context, args: &[Value]) -> EvalResult {
    builtin_this_command_keys_vector_impl(eval.read_command_keys(), args)
}

pub(crate) fn builtin_this_command_keys_vector_impl(
    read_command_keys: &[Value],
    args: &[Value],
) -> EvalResult {
    expect_args("this-command-keys-vector", &args, 0)?;
    if !read_command_keys.is_empty() {
        return Ok(Value::vector(read_command_keys.to_vec()));
    }
    Ok(Value::vector(Vec::<Value>::new()))
}

pub(crate) use neovm_eval::emacs_core::builtins::builtin_this_single_command_keys;
#[allow(unused_imports)] // preserve the historical in-crate helper path
pub(crate) use neovm_eval::emacs_core::builtins::builtin_this_single_command_keys_impl;
use neovm_eval::emacs_core::builtins::single_command_key_vector_in_state;

pub(crate) fn builtin_this_single_command_raw_keys_impl(
    read_raw_command_keys: &[Value],
    args: &[Value],
) -> EvalResult {
    expect_args("this-single-command-raw-keys", &args, 0)?;
    Ok(single_command_key_vector_in_state(read_raw_command_keys))
}

/// `(this-single-command-raw-keys)` -> vector of raw keys for current command.
pub(crate) fn builtin_this_single_command_raw_keys(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    builtin_this_single_command_raw_keys_impl(eval.read_raw_command_keys(), args)
}

/// `(clear-this-command-keys &optional KEEP-RECORD)` -> nil.
///
/// Clears current command-key context used by `this-command-keys*`.
/// When KEEP-RECORD is nil or omitted, also clears recent input history used
/// by `recent-keys`.
pub(crate) fn builtin_clear_this_command_keys(eval: &mut Context, args: &[Value]) -> EvalResult {
    builtin_clear_this_command_keys_in_runtime(eval, args)
}

pub(crate) trait CommandKeyRuntime {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn read_command_keys(&self) -> &[Value];
    fn clear_command_key_state(&mut self, keep_record: bool);
}

impl CommandKeyRuntime for Context {
    fn read_command_keys(&self) -> &[Value] {
        Context::read_command_keys(self)
    }

    fn clear_command_key_state(&mut self, keep_record: bool) {
        Context::clear_command_key_state(self, keep_record);
    }
}

pub(crate) fn builtin_clear_this_command_keys_in_runtime(
    runtime: &mut impl CommandKeyRuntime,
    args: &[Value],
) -> EvalResult {
    expect_max_args("clear-this-command-keys", &args, 1)?;
    let keep_record = args.first().is_some_and(|arg| arg.is_truthy());
    runtime.clear_command_key_state(keep_record);
    Ok(Value::NIL)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn command_remapping_keymap_arg_valid(value: &Value, symbol_mode: SymbolMode) -> bool {
    // Oracle accepts cons/list keymap-like objects in this slot, not just valid keymaps.
    // Non-keymap cons cells are silently treated as "no remap found".
    value.is_cons() || is_list_keymap(value, symbol_mode)
}

fn command_remapping_explicit_keymaps(ctx: &Context, value: &Value) -> Vec<Value> {
    let symbol_mode = ctx.symbol_mode();
    if is_list_keymap(value, symbol_mode) {
        return vec![*value];
    }

    let Some(items) = list_to_vec(value) else {
        return Vec::new();
    };
    if items.is_empty() {
        return Vec::new();
    }
    if get_keymap_in_obarray(&ctx.obarray(), &items[0], false, symbol_mode)
        .ok()
        .filter(|value| is_list_keymap(value, symbol_mode))
        .is_none()
    {
        return Vec::new();
    }

    items
        .into_iter()
        .filter_map(|item| {
            get_keymap_in_obarray(&ctx.obarray(), &item, false, symbol_mode)
                .ok()
                .filter(|value| is_list_keymap(value, symbol_mode))
        })
        .collect()
}

fn command_remapping_lookup_in_keymaps(
    keymaps: &[Value],
    command_name: SymId,
    obarray: Option<&Obarray>,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    keymap_command_remapping_lookup_in_keymaps_in_obarray(
        keymaps,
        command_name,
        obarray,
        symbol_mode,
    )
}

fn command_remapping_command_name(command: &Value, symbol_mode: SymbolMode) -> Option<SymId> {
    keymap_command_remapping_command_name(command, symbol_mode)
}

fn command_remapping_normalize_target(raw: Value, symbol_mode: SymbolMode) -> Value {
    keymap_command_remapping_normalize_target(raw, symbol_mode)
}

/// Whether `where-is-internal` follows menu-item indirections (`NOINDIRECT`
/// nil) or matches raw stored bindings directly (`NOINDIRECT` non-nil).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WhereIsIndirection {
    Resolve,
    Direct,
}

impl WhereIsIndirection {
    fn from_noindirect(noindirect: bool) -> Self {
        if noindirect {
            Self::Direct
        } else {
            Self::Resolve
        }
    }
}

fn binding_matches_definition(
    binding: &Value,
    definition: &Value,
    indirection: WhereIsIndirection,
    symbol_mode: SymbolMode,
) -> bool {
    if binding.is_nil() {
        return definition.is_nil();
    }
    if indirection == WhereIsIndirection::Resolve
        && let Some(command) = menu_item_command(binding, symbol_mode)
    {
        return binding_matches_definition(&command, definition, indirection, symbol_mode);
    }
    // If binding is a keymap (prefix), it doesn't match a command definition
    if is_list_keymap(binding, symbol_mode) {
        return false;
    }
    // GNU compares symbol objects with EQ, including positioned projections.
    if let (Some(binding_symbol), Some(definition_symbol)) = (
        binding.as_symbol_id(symbol_mode),
        definition.as_symbol_id(symbol_mode),
    ) {
        return binding_symbol == definition_symbol;
    }
    // Subr comparison
    if let (Some(bid), Some(did)) = (binding.as_subr_id(), definition.as_subr_id()) {
        return bid == did;
    }
    // Check if binding is a symbol matching a Subr definition name
    if let Some(bname) = binding.as_symbol_name(symbol_mode)
        && let Some(id) = definition.as_subr_id()
    {
        return bname == resolve_sym(id);
    }
    eq_value_swp(binding, definition, symbol_mode == SymbolMode::Positioned)
}

fn menu_item_command(binding: &Value, symbol_mode: SymbolMode) -> Option<Value> {
    if !binding.is_cons() || !KeymapMarker::MenuItem.is_value(binding.cons_car(), symbol_mode) {
        return None;
    }
    let tail = binding.cons_cdr();
    if !tail.is_cons() {
        return None;
    }
    let after_label = tail.cons_cdr();
    if after_label.is_cons() {
        Some(after_label.cons_car())
    } else {
        None
    }
}

/// Parsed, immutable form of GNU's `Vwhere_is_preferred_modifier`.
///
/// The Lisp variable accepts GNU `parse_solitary_modifier` spellings, but the
/// selection algorithm needs only this closed subset.  Keeping the parsed
/// state in an enum prevents arbitrary integers or a fresh Lisp lookup from
/// entering the candidate loop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WhereIsPreferredModifier {
    Unspecified,
    Control,
    Meta,
    Shift,
    Super,
    Hyper,
    Alt,
}

impl WhereIsPreferredModifier {
    fn snapshot(
        vars: VariableView<'_>,
        buf: Option<&crate::buffer::Buffer>,
        symbol_mode: SymbolMode,
    ) -> Self {
        static VARIABLE: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
        let variable = *VARIABLE.get_or_init(|| intern("where-is-preferred-modifier"));
        match vars
            .value_in_buffer(buf, variable)
            .and_then(|value| value.as_symbol_name(symbol_mode))
        {
            Some("C" | "ctrl" | "control") => Self::Control,
            Some("M" | "meta") => Self::Meta,
            Some("S" | "shift") => Self::Shift,
            Some("s" | "super") => Self::Super,
            Some("H" | "hyper") => Self::Hyper,
            Some("A" | "alt") => Self::Alt,
            _ => Self::Unspecified,
        }
    }

    const fn mask(self) -> i64 {
        match self {
            Self::Unspecified => 0,
            Self::Control => KEY_CHAR_CTRL,
            Self::Meta => KEY_CHAR_META,
            Self::Shift => KEY_CHAR_SHIFT,
            Self::Super => KEY_CHAR_SUPER,
            Self::Hyper => KEY_CHAR_HYPER,
            Self::Alt => KEY_CHAR_ALT,
        }
    }

    const fn is_specified(self) -> bool {
        !matches!(self, Self::Unspecified)
    }
}

/// Result of applying GNU `preferred_sequence_p` to one candidate.
///
/// GNU represents these states as 0/1/2.  The enum makes it impossible to
/// confuse a rejected sequence with a usable fallback at Rust call sites.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WhereIsSequencePreference {
    Rejected,
    Acceptable,
    Preferred,
}

fn where_is_sequence_preference(
    preferred_modifier: WhereIsPreferredModifier,
    seq: &[Value],
) -> WhereIsSequencePreference {
    let preferred_mask = preferred_modifier.mask();
    let mut result = WhereIsSequencePreference::Acceptable;

    for event in seq {
        let Some(code) = event.as_fixnum() else {
            return WhereIsSequencePreference::Rejected;
        };
        let modifiers = code & (KEY_CHAR_MOD_MASK & !KEY_CHAR_META);
        if modifiers == preferred_mask {
            result = WhereIsSequencePreference::Preferred;
        } else if modifiers != 0 {
            return WhereIsSequencePreference::Rejected;
        }
    }

    result
}

fn select_where_is_preferred_sequence(
    preferred_modifier: WhereIsPreferredModifier,
    sequences: &[Vec<Value>],
) -> &Vec<Value> {
    if let Some(seq) = sequences.iter().find(|seq| {
        where_is_sequence_preference(preferred_modifier, seq)
            == WhereIsSequencePreference::Preferred
    }) {
        return seq;
    }

    if preferred_modifier.is_specified() {
        for seq in sequences {
            if where_is_sequence_preference(preferred_modifier, seq)
                != WhereIsSequencePreference::Rejected
            {
                return seq;
            }
        }
    }

    &sequences[0]
}

fn where_is_prefix_starts_with_mouse_event(prefix: &[Value], symbol_mode: SymbolMode) -> bool {
    let Some(name) = prefix
        .first()
        .and_then(|event| event.as_symbol_name(symbol_mode))
    else {
        return false;
    };
    let base = event_symbol_base_for_mouse_event_filter(name);
    matches!(
        base.as_str(),
        "menu-bar"
            | "tab-bar"
            | "tool-bar"
            | "tab-line"
            | "header-line"
            | "mode-line"
            | "mouse-1"
            | "mouse-2"
            | "mouse-3"
            | "mouse-4"
            | "mouse-5"
    )
}

fn event_symbol_base_for_mouse_event_filter(mut name: &str) -> String {
    while let Some((prefix, rest)) = name.split_once('-') {
        if matches!(
            prefix,
            "A" | "alt"
                | "C"
                | "control"
                | "H"
                | "hyper"
                | "M"
                | "meta"
                | "S"
                | "shift"
                | "s"
                | "super"
        ) {
            name = rest;
        } else {
            break;
        }
    }

    for mouse_prefix in [
        "down-mouse-",
        "drag-mouse-",
        "double-mouse-",
        "triple-mouse-",
    ] {
        if let Some(button) = name.strip_prefix(mouse_prefix) {
            return format!("mouse-{button}");
        }
    }

    name.to_string()
}

fn collect_where_is_accessible_maps(
    obarray: &Obarray,
    keymap: &Value,
    prefix: &mut Vec<Value>,
    out: &mut Vec<(Vec<Value>, Value)>,
    seen: &mut Vec<Value>,
    depth: usize,
    symbol_mode: SymbolMode,
) {
    if depth > 50 {
        return;
    }
    for seen_map in seen.iter() {
        if where_is_keymap_value_eq(seen_map, keymap) {
            return;
        }
    }

    seen.push(*keymap);
    out.push((prefix.clone(), *keymap));

    let mut bindings = Vec::new();
    list_keymap_for_each_binding(
        keymap,
        Some(obarray),
        |event, binding| bindings.push((event, binding)),
        symbol_mode,
    );
    for (event, binding) in &bindings {
        let Some(prefix_keymap) = where_is_binding_prefix_keymap(obarray, binding, symbol_mode)
        else {
            continue;
        };
        prefix.push(*event);
        collect_where_is_accessible_maps(
            obarray,
            &prefix_keymap,
            prefix,
            out,
            seen,
            depth + 1,
            symbol_mode,
        );
        prefix.pop();
    }

    // Composed keymaps `(keymap SUBMAP... . PARENT)` embed sibling keymaps that
    // share this prefix, and plain keymaps carry their parent as the spine tail.
    // GNU's `map_keymap` / `Faccessible_keymaps` descend into all of them, so a
    // binding reachable only through a composed submap (e.g. evil/general active
    // state maps, whose leader `SPC` lives in a `make-composed-keymap` submap)
    // is still found by the reverse where-is scan. Scan each at the SAME prefix.
    for sibling in
        super::keymap::list_keymap_sibling_keymaps_in_obarray(Some(obarray), keymap, symbol_mode)
    {
        collect_where_is_accessible_maps(
            obarray,
            &sibling,
            prefix,
            out,
            seen,
            depth + 1,
            symbol_mode,
        );
    }

    seen.pop();
}

/// Return raw reverse-lookup candidates, selecting GNU's complete lazy index
/// only for the mode in which GNU enables it (`nomenus && !noindirect`).
fn where_is_raw_sequences(
    eval: &mut Context,
    keymaps: &[Value],
    definition: Value,
    no_menu_bindings: bool,
    noindirect: bool,
) -> Vec<Vec<Value>> {
    let symbol_mode = eval.symbol_mode();
    if no_menu_bindings && !noindirect && eval.symbol_mode() == SymbolMode::Bare {
        ensure_where_is_reverse_index(eval, keymaps);
        return eval
            .interactive()
            .cached_where_is_sequences(keymaps, definition)
            .expect("where-is reverse index was just ensured");
    }

    // GNU clears the shared reverse cache when asked to use a lookup mode for
    // which the index is not semantically complete.
    eval.interactive_mut().clear_where_is_reverse_index();
    let mut sequences = Vec::new();
    for keymap in keymaps {
        collect_where_is_sequences_value(
            eval.obarray(),
            keymap,
            &definition,
            &mut sequences,
            no_menu_bindings,
            noindirect,
            0,
            symbol_mode,
        );
    }
    sequences
}

fn ensure_where_is_reverse_index(eval: &mut Context, keymaps: &[Value]) {
    if eval
        .interactive()
        .cached_where_is_reverse_index(keymaps)
        .is_some()
    {
        return;
    }

    let index = build_where_is_reverse_index(eval.obarray(), keymaps);
    eval.interactive_mut().install_where_is_reverse_index(index);
}

fn where_is_indexed_command_remapping(
    eval: &mut Context,
    keymaps: &[Value],
    command: SymId,
) -> Option<Value> {
    let symbol_mode = eval.symbol_mode();
    if symbol_mode == SymbolMode::Positioned {
        eval.interactive_mut().clear_where_is_reverse_index();
        return command_remapping_lookup_in_keymaps(
            keymaps,
            command,
            Some(eval.obarray()),
            symbol_mode,
        );
    }
    ensure_where_is_reverse_index(eval, keymaps);
    #[cfg(test)]
    eval.interactive_mut()
        .note_where_is_reverse_index_remapping_lookup();
    eval.interactive()
        .cached_where_is_reverse_index(keymaps)
        .expect("where-is reverse index was just ensured")
        .remapping_for(command)
}

/// Scan every accessible binding once and group its key sequences by command.
/// In contrast, calling `collect_where_is_sequences_value` for every M-x
/// candidate scans the same map graph thousands of times.
fn build_where_is_reverse_index(obarray: &Obarray, keymaps: &[Value]) -> WhereIsReverseIndex {
    // Snapshot the mutation epoch BEFORE scanning so any concurrent thread's
    // `define-key` or keymap-autoload mutation during the walk invalidates the
    // resulting index rather than being stamped as already observed.
    let epoch = keymap_mutation_epoch();
    let mut sequences_by_definition: HashMap<WhereIsDefinitionKey, Vec<Vec<Value>>> =
        HashMap::new();
    let mut remapping_by_command = HashMap::new();

    for keymap in keymaps {
        let mut maps = Vec::new();
        let mut prefix = Vec::new();
        let mut seen = Vec::new();
        collect_where_is_accessible_maps(
            obarray,
            keymap,
            &mut prefix,
            &mut maps,
            &mut seen,
            0,
            SymbolMode::Bare,
        );

        for (map_prefix, map) in maps {
            if where_is_prefix_starts_with_mouse_event(&map_prefix, SymbolMode::Bare) {
                continue;
            }

            list_keymap_for_each_binding(
                &map,
                Some(obarray),
                |event, binding| {
                    let mut sequence = map_prefix.clone();
                    sequence.push(event);
                    if let Some(command) =
                        where_is_remap_pseudo_key_command(&sequence, SymbolMode::Bare)
                            .and_then(|command| command.as_bare_symbol_id())
                    {
                        remapping_by_command.entry(command).or_insert_with(|| {
                            command_remapping_normalize_target(binding, SymbolMode::Bare)
                        });
                    }
                    let Some(definition) =
                        WhereIsDefinitionKey::from_value(get_keyelt(binding, SymbolMode::Bare))
                    else {
                        return;
                    };
                    let sequences = sequences_by_definition.entry(definition).or_default();
                    if !sequences.contains(&sequence) {
                        sequences.push(sequence);
                    }
                },
                SymbolMode::Bare,
            );
        }
    }

    let has_unloaded_autoload_member =
        keymaps_have_unloaded_autoload_member(obarray, keymaps, SymbolMode::Bare);
    let state = WhereIsKeymapState::new(keymaps, epoch, has_unloaded_autoload_member);
    WhereIsReverseIndex::from_parts(state, sequences_by_definition, remapping_by_command)
}

fn collect_where_is_sequences_value(
    obarray: &Obarray,
    keymap: &Value,
    definition: &Value,
    out: &mut Vec<Vec<Value>>,
    no_menu_bindings: bool,
    noindirect: bool,
    depth: usize,
    symbol_mode: SymbolMode,
) -> bool {
    let mut maps = Vec::new();
    let mut prefix = Vec::new();
    let mut seen = Vec::new();
    collect_where_is_accessible_maps(
        obarray,
        keymap,
        &mut prefix,
        &mut maps,
        &mut seen,
        depth,
        symbol_mode,
    );

    for (map_prefix, map) in maps {
        if no_menu_bindings && where_is_prefix_starts_with_mouse_event(&map_prefix, symbol_mode) {
            continue;
        }

        let mut bindings: Vec<(Value, Value)> = Vec::new();
        list_keymap_for_each_binding(
            &map,
            Some(obarray),
            |event, binding| bindings.push((event, binding)),
            symbol_mode,
        );
        for (event, binding) in bindings {
            // GNU `where_is_internal_1`: reduce the stored binding through
            // `get_keyelt` (unless NOINDIRECT), so an old-style `(STRING . DEFN)`
            // menu label or a `(menu-item NAME DEFN ...)` wrapper matches its
            // underlying command. Forward `lookup-key` already does this; the
            // reverse scan must too, or leader hints like Doom's `SPC f r`
            // (bound as `("Recent files" . recentf-open-files)`) never resolve.
            let indirection = WhereIsIndirection::from_noindirect(noindirect);
            let candidate = match indirection {
                WhereIsIndirection::Direct => binding,
                WhereIsIndirection::Resolve => get_keyelt(binding, symbol_mode),
            };
            if !binding_matches_definition(&candidate, definition, indirection, symbol_mode) {
                continue;
            }
            let mut sequence = map_prefix.clone();
            sequence.push(event);
            if !out.contains(&sequence) {
                out.push(sequence);
            }
        }
    }

    false
}

fn where_is_keymap_value_eq(a: &Value, b: &Value) -> bool {
    matches!((a.kind(), b.kind()), (ValueKind::Cons, ValueKind::Cons)) && a == b
}

fn where_is_binding_prefix_keymap(
    obarray: &Obarray,
    binding: &Value,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    // Mirror GNU `accessible_keymaps_1`: reduce the stored binding through
    // `get_keyelt` (stripping a `(menu-item NAME DEFN ...)` wrapper or an
    // old-style `(STRING . DEFN)` menu label), THEN resolve the result to a
    // keymap. This is what lets a string-labelled symbol prefix such as Doom's
    // evil-state leader entry `(?\s "<leader>" . doom/leader)` — whose value is
    // `("<leader>" . doom/leader)` — descend into `doom/leader`'s keymap. A bare
    // keymap, a symbol whose function cell is a keymap, and both wrapper forms
    // all collapse to the same path here.
    let reduced = get_keyelt(*binding, symbol_mode);
    if is_list_keymap(&reduced, symbol_mode) {
        return Some(reduced);
    }
    let sym_name = reduced.as_symbol_name(symbol_mode)?;
    let func = obarray.indirect_function(sym_name)?;
    if is_list_keymap(&func, symbol_mode) {
        Some(func)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Thing-at-point extraction helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
#[cfg(test)]
#[path = "tests/interactive_test.rs"]
mod tests;
