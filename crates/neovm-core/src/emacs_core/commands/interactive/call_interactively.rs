//! `call-interactively`: one port of GNU `Fcall_interactively`
//! (src/callint.c:252-814).
//!
//! The order of the steps is GNU's, because every step can run Lisp that
//! sees what the earlier ones did.  Two types carry what GNU keeps in
//! parallel arrays:
//!
//! - [`InteractiveArg`] is one argument with GNU's `args[i]`, `visargs[i]`
//!   and `varies[i]`.
//! - [`ArgOrigin`] is GNU's `varies[i]` code: whether the command goes into
//!   `command-history`, and how the argument is written there.

use super::super::error::{EvalResult, Flow, signal};
use super::super::eval::Context;
use super::super::eval::interactive_registry::InteractiveFormSymbol;
use super::super::intern::{WellKnown, intern};
use super::super::value::*;
use crate::emacs_core::coding::requote_c_error_message;
use crate::emacs_core::error::LispCondition;
use crate::emacs_core::eval::command_loop::CommandLoopSymbol;
use crate::emacs_core::{keyboard, marker, minibuffer, textprop, window_cmds};
use crate::heap_types::LispString;
use crate::tagged::SymbolMode;
use crate::window::WindowId;
use neovm_eval::emacs_core::builtins::{self, collections, strings, symbols};
use neovm_value::emacs_char;
use neovm_value::forward::KeyboardVariable;

/// `(call-interactively FUNCTION &optional RECORD-FLAG KEYS)`
pub(crate) fn builtin_call_interactively_3(
    eval: &mut Context,
    function: Value,
    record_flag: Value,
    keys: Value,
) -> EvalResult {
    let scope = eval.specpdl().len();
    let mut rooted = RootedValues::new(eval);
    rooted.keep(eval, function);
    rooted.keep(eval, keys);
    let command = InteractiveCall {
        function,
        recording: if record_flag.is_nil() {
            HistoryPolicy::WhenInputWasRead
        } else {
            HistoryPolicy::Always
        },
    };
    let result = command.run(eval, keys, &mut rooted);
    eval.unbind_to_with_result(scope, result)
}

/// The Lisp values one invocation holds in Rust, on one specpdl root slot.
///
/// Reading an argument can run any Lisp, and so collect garbage, while the
/// earlier arguments are only in Rust variables.
struct RootedValues {
    slot: crate::emacs_core::eval::SpecpdlRootSlot,
    values: Value,
}

impl RootedValues {
    fn new(eval: &mut Context) -> Self {
        Self {
            slot: eval.push_specpdl_root_slot(Value::NIL),
            values: Value::NIL,
        }
    }

    /// Keep VALUE alive until the invocation ends.
    fn keep(&mut self, eval: &mut Context, value: Value) -> Value {
        if value.is_heap_object() {
            self.values = Value::cons(value, self.values);
            eval.set_specpdl_root_slot(&self.slot, self.values);
        }
        value
    }
}

/// GNU's RECORD-FLAG argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HistoryPolicy {
    /// RECORD-FLAG is nil: record a command only when the user typed
    /// something to answer its interactive spec.
    WhenInputWasRead,
    Always,
}

/// When a `*` spec signals `buffer-read-only`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReadOnlySignal {
    /// There is nothing more to signal.
    Settled,
    /// GNU's `record_then_fail`: the arguments come only from the prefix
    /// argument and the region, so the command goes into the history first.
    AfterRecording,
}

/// The four variables GNU saves on entry and stores again just before the
/// call, so that a minibuffer command run while an argument was read does
/// not pass for this command (callint.c:281-284, 340-343, 796-799).
#[derive(Clone, Copy, Debug)]
struct CommandIdentity {
    this_command: Value,
    this_original_command: Value,
    real_this_command: Value,
    /// `KVAR (current_kboard, Vlast_command)`.
    last_command: Value,
}

impl CommandIdentity {
    fn capture(eval: &mut Context, rooted: &mut RootedValues) -> Self {
        let read = |eval: &Context, symbol: CommandLoopSymbol| {
            eval.eval_symbol_by_id(symbol.id()).unwrap_or(Value::NIL)
        };
        let identity = Self {
            this_command: read(eval, CommandLoopSymbol::ThisCommand),
            this_original_command: read(eval, CommandLoopSymbol::ThisOriginalCommand),
            real_this_command: read(eval, CommandLoopSymbol::RealThisCommand),
            last_command: eval
                .kvar(eval.current_kboard(), KeyboardVariable::LastCommand)
                .unwrap_or(Value::NIL),
        };
        for value in [
            identity.this_command,
            identity.this_original_command,
            identity.real_this_command,
            identity.last_command,
        ] {
            rooted.keep(eval, value);
        }
        identity
    }

    fn restore(self, eval: &mut Context) {
        eval.assign_by_id(CommandLoopSymbol::ThisCommand.id(), self.this_command);
        eval.assign_by_id(
            CommandLoopSymbol::ThisOriginalCommand.id(),
            self.this_original_command,
        );
        eval.assign_by_id(
            CommandLoopSymbol::RealThisCommand.id(),
            self.real_this_command,
        );
        eval.kset(
            eval.current_kboard(),
            KeyboardVariable::LastCommand,
            self.last_command,
        );
    }
}

/// One `call-interactively` of FUNCTION.
#[derive(Clone, Copy, Debug)]
struct InteractiveCall {
    function: Value,
    recording: HistoryPolicy,
}

impl InteractiveCall {
    fn run(self, eval: &mut Context, keys: Value, rooted: &mut RootedValues) -> EvalResult {
        let identity = CommandIdentity::capture(eval, rooted);
        // The bindings go above the roots, so that undoing them after the
        // arguments are read keeps the arguments alive.
        let bindings = eval.specpdl().len();
        // Code run from the minibuffer can ask for the command that opened it.
        eval.try_specbind(intern("current-minibuffer-command"), identity.this_command)?;

        let keys = if keys.is_nil() {
            let keys = Value::vector(eval.read_command_keys().to_vec());
            rooted.keep(eval, keys)
        } else if keys.is_vector() {
            keys
        } else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("vectorp"), keys],
            ));
        };
        // "Save this now, since use of minibuffer will clobber it."
        let prefix_arg = eval.visible_variable_value_or_nil("current-prefix-arg");
        rooted.keep(eval, prefix_arg);
        let recursive_minibuffers = if self.function.is_symbol(eval.symbol_mode()) {
            symbols::builtin_get_2(
                eval,
                self.function,
                Value::symbol("enable-recursive-minibuffers"),
            )?
        } else {
            Value::NIL
        };

        // This loads an autoload, so it comes before any `commandp` error.
        let form = eval.apply(InteractiveFormSymbol::value(), vec![self.function])?;
        if !form.is_cons() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("commandp"), self.function],
            ));
        }
        rooted.keep(eval, form);
        let spec = builtins::builtin_car_1(eval, form.cons_cdr())?;
        let Some(code) = spec.as_lisp_string() else {
            return self.call_with_spec_form(eval, spec, identity, rooted);
        };
        let code = code.as_bytes().to_vec();

        let mut reader = ArgumentReader {
            call: self,
            events: InvokingEvents::new(eval, keys),
            prefix_arg,
            up_event: None,
            point_marker: None,
            args: Vec::new(),
            rooted,
        };
        let result = reader
            .read_all(eval, &code, recursive_minibuffers)
            .and_then(|read_only| {
                eval.unbind_to_with_result(bindings, Ok(Value::NIL))?;
                eval.maybe_quit()?;
                reader.record(eval)?;
                let args = reader.call_args(eval)?;
                if read_only == ReadOnlySignal::AfterRecording {
                    barf_if_buffer_read_only(eval)?;
                }
                Ok(args)
            });
        reader.release_point_marker(eval, result.as_deref().unwrap_or_default());
        let args = result?;

        identity.restore(eval);
        eval.try_specbind(intern("command-debug-status"), Value::NIL)?;
        let mut funcall = Vec::with_capacity(args.len() + 1);
        funcall.push(self.function);
        funcall.extend(args);
        eval.apply(funcall_interactively(), funcall)
    }

    /// SPEC is an expression whose value is the argument list
    /// (callint.c:318-347).
    fn call_with_spec_form(
        self,
        eval: &mut Context,
        spec: Value,
        identity: CommandIdentity,
        rooted: &mut RootedValues,
    ) -> EvalResult {
        let definition = symbols::builtin_indirect_function_2(eval, self.function, Value::T)?;
        // `CLOSUREP (funval) && CONSP (AREF (funval, CLOSURE_CODE))`: only an
        // interpreted closure has an environment for its spec.
        let environment = if definition
            .closure_body_value()
            .is_some_and(|body| body.is_cons())
        {
            definition.closure_env().flatten().unwrap_or(Value::NIL)
        } else {
            Value::NIL
        };
        rooted.keep(eval, environment);
        let events_before = eval.num_input_events();
        let args = eval.eval_value_with_lexical_arg(spec, Some(environment))?;
        rooted.keep(eval, args);

        if eval.num_input_events() != events_before || self.recording == HistoryPolicy::Always {
            let recorded = builtins::builtin_copy_sequence_1(eval, args)?;
            rooted.keep(eval, recorded);
            let mut tail = recorded;
            while tail.is_cons() {
                tail.set_car(quotify_arg(eval, tail.cons_car()));
                tail = tail.cons_cdr();
            }
            self.fix_command(eval, recorded)?;
            self.add_to_command_history(eval, recorded)?;
        }

        identity.restore(eval);
        builtins::builtin_apply_slice(eval, &[funcall_interactively(), self.function, args])
    }

    /// GNU `fix_command` (callint.c:174-226): put the forms that the
    /// command's `interactive-args` property names in place of the values,
    /// then drop the trailing nils of its optional arguments.
    fn fix_command(self, eval: &mut Context, values: Value) -> Result<(), Flow> {
        if !values.is_cons() || !self.function.is_symbol(eval.symbol_mode()) {
            return Ok(());
        }
        let replacements =
            symbols::builtin_get_2(eval, self.function, Value::symbol("interactive-args"))?;
        if replacements.is_cons() {
            let mut tail = values;
            let mut index = 0;
            while tail.is_cons() {
                let replacement =
                    builtins::builtin_assq_2(eval, Value::fixnum(index), replacements)?;
                if replacement.is_cons() {
                    tail.set_car(replacement.cons_cdr());
                }
                tail = tail.cons_cdr();
                index += 1;
            }
        }

        let arity = symbols::builtin_func_arity_1(eval, self.function)?;
        // An `&rest` function has no number here, and its nils can matter.
        let (Some(required), Some(_)) =
            (arity.cons_car().as_fixnum(), arity.cons_cdr().as_fixnum())
        else {
            return Ok(());
        };
        let mut last_used = None;
        let mut tail = values;
        let mut index = 0;
        while tail.is_cons() {
            if !tail.cons_car().is_nil() {
                last_used = Some((index, tail));
            }
            tail = tail.cons_cdr();
            index += 1;
        }
        if let Some((index, cell)) = last_used
            && index > 0
            && index >= required - 1
        {
            cell.set_cdr(Value::NIL);
        }
        Ok(())
    }

    /// `calln (Qadd_to_history, Qcommand_history, (FUNCTION . ARGS), nil, t)`.
    fn add_to_command_history(self, eval: &mut Context, args: Value) -> Result<(), Flow> {
        let command = Value::cons(self.function, args);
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
}

fn funcall_interactively() -> Value {
    Value::from_sym_id(WellKnown::FuncallInteractively.id())
}

/// GNU `quotify_arg` (callint.c:127-136): `(quote EXP)` unless EXP evaluates
/// to itself.
fn quotify_arg(eval: &Context, exp: Value) -> Value {
    let symbol_mode = eval.symbol_mode();
    let constant_symbol =
        exp.is_nil() || eq_value_swp(&exp, &Value::T, symbol_mode == SymbolMode::Positioned);
    if exp.is_cons() || (exp.is_symbol(symbol_mode) && !constant_symbol) {
        Value::list(vec![Value::symbol("quote"), exp])
    } else {
        exp
    }
}

fn barf_if_buffer_read_only(eval: &mut Context) -> Result<(), Flow> {
    builtins::misc_eval::builtin_barf_if_buffer_read_only(eval, &[]).map(|_| ())
}

/// GNU `error (FORMAT)`: `doprnt` writes FORMAT's quotes in the current
/// `text-quoting-style`.
fn c_error(eval: &Context, format: &str) -> Flow {
    signal(
        "error",
        vec![Value::string(requote_c_error_message(
            format,
            eval.effective_text_quoting_style(),
        ))],
    )
}

/// `EVENT_HAS_PARAMETERS (event)` (keyboard.h).
fn event_has_parameters(event: Value) -> bool {
    event.is_cons()
}

/// The window an event with parameters happened in:
/// `(EVENT (WINDOW ...) ...)`.
fn event_window(event: Value) -> Option<Value> {
    let nested = |value: Value| value.is_cons().then_some(value);
    let window = nested(nested(nested(event)?.cons_cdr())?.cons_car())?.cons_car();
    window.is_window().then_some(window)
}

/// The events that invoked the command, for `@` and `e`: GNU's `keys`,
/// `key_count` and `next_event`.
#[derive(Debug)]
struct InvokingEvents {
    /// The KEYS vector, rooted by the invocation.
    keys: Value,
    next: usize,
}

impl InvokingEvents {
    fn new(eval: &Context, keys: Value) -> Self {
        let mut events = Self { keys, next: 0 };
        events.skip_plain_events(eval);
        events
    }

    fn next(&self) -> Option<Value> {
        self.keys
            .as_vector_data()
            .and_then(|keys| keys.get(self.next))
    }

    /// Step past the current event to the next one `e` can use.
    fn advance(&mut self, eval: &Context) {
        self.next += 1;
        self.skip_plain_events(eval);
    }

    /// `inhibit-mouse-event-check` lets a command take a plain event too.
    fn skip_plain_events(&mut self, eval: &Context) {
        if eval
            .visible_variable_value_or_nil("inhibit-mouse-event-check")
            .is_truthy()
        {
            return;
        }
        while self
            .next()
            .is_some_and(|event| !event_has_parameters(event))
        {
            self.next += 1;
        }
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
/// The other readers (`Fread_string`, `Fcompleting_read`, ...) are C calls
/// in GNU, which do not look at the function cell.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum CallintLispFunction {
    /// `D`, `f`, `F` and `G` (callint.c:228-235); lisp/minibuffer.el.
    ReadFileName,
    /// The `^` prefix (callint.c:414); lisp/simple.el.
    HandleShiftSelection,
    /// `command-history` (callint.c:336, 783); lisp/subr.el.
    AddToHistory,
    /// `n`, and `N` without a prefix argument (callint.c:645); lisp/subr.el.
    ReadNumber,
    /// `R` (callint.c:663); lisp/simple.el.
    UseRegionP,
    /// `x` (callint.c:704); lisp/simple.el.
    ReadMinibuffer,
    /// `X` (callint.c:709); lisp/simple.el.
    EvalMinibuffer,
}

impl CallintLispFunction {
    fn call(self, eval: &mut Context, args: Vec<Value>) -> EvalResult {
        eval.apply(Value::symbol(<&'static str>::from(self)), args)
    }
}

/// The code letters of an `interactive` string, by their byte.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::FromRepr)]
#[repr(u8)]
enum CodeLetter {
    FunctionName = b'a',
    ExistingBuffer = b'b',
    Buffer = b'B',
    Character = b'c',
    Command = b'C',
    Point = b'd',
    DirectoryName = b'D',
    InvokingEvent = b'e',
    ExistingFile = b'f',
    File = b'F',
    FileWithDirectoryDefault = b'G',
    Ignore = b'i',
    KeySequence = b'k',
    KeySequenceToDefine = b'K',
    UpEvent = b'U',
    Mark = b'm',
    StringWithInputMethod = b'M',
    PrefixOrNumber = b'N',
    Number = b'n',
    RawPrefix = b'P',
    NumericPrefix = b'p',
    ActiveRegion = b'R',
    Region = b'r',
    String = b's',
    Symbol = b'S',
    Variable = b'v',
    Expression = b'x',
    EvaluatedExpression = b'X',
    CodingSystemWithPrefix = b'Z',
    CodingSystem = b'z',
}

/// Which `read-file-name` arguments a file code letter uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileNameKind {
    Directory,
    Existing,
    MayNotExist,
    MayNotExistWithDirectoryDefault,
}

/// Which key-sequence reader a letter uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KeySequenceKind {
    /// `k`: `read-key-sequence`.
    Look,
    /// `K`: `read-key-sequence-vector`, which keeps the case of the last
    /// event because the sequence is to be defined.
    Define,
}

/// A position that `command-history` records as the call that finds it.
///
/// GNU's positive `varies[i]` codes index `callint_argfuns`
/// (callint.c:151-153), so that repeating the command uses the position at
/// that time.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum PositionSource {
    Point,
    Mark,
    RegionBeginning,
    RegionEnd,
    UseRegionBeginning,
    UseRegionEnd,
}

/// How the command receives a position argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PositionPassing {
    Integer,
    /// `R` passes nil, or the markers themselves.
    AsRead,
}

impl PositionSource {
    /// GNU converts the codes 1 to 4 only (callint.c:789-791).
    const fn passing(self) -> PositionPassing {
        match self {
            Self::Point | Self::Mark | Self::RegionBeginning | Self::RegionEnd => {
                PositionPassing::Integer
            }
            Self::UseRegionBeginning | Self::UseRegionEnd => PositionPassing::AsRead,
        }
    }
}

/// Where an argument came from: GNU's `varies[i]`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ArgOrigin {
    /// Code 0: the user was asked for it, so the command is recorded.
    Terminal,
    /// Code -1: it belongs to this invocation (the prefix argument, an
    /// event, nothing at all).
    Invocation,
    /// Codes 1 to 6.
    Position(PositionSource),
}

/// One argument of the command.
#[derive(Clone, Copy, Debug)]
struct InteractiveArg {
    value: Value,
    /// GNU's `visargs[i]`: what `%s` shows for it in a later prompt.
    shown: Value,
    origin: ArgOrigin,
}

impl InteractiveArg {
    /// An argument the user was asked for, which later prompts show as
    /// SHOWN.
    fn read(value: Value, shown: Value) -> Self {
        Self {
            value,
            // callint.c:760-761.
            shown: if shown.is_nil() && value.is_string() {
                value
            } else {
                shown
            },
            origin: ArgOrigin::Terminal,
        }
    }

    fn of_invocation(value: Value) -> Self {
        Self {
            origin: ArgOrigin::Invocation,
            ..Self::read(value, Value::NIL)
        }
    }

    fn position(value: Value, source: PositionSource) -> Self {
        Self {
            value,
            shown: Value::NIL,
            origin: ArgOrigin::Position(source),
        }
    }

    /// The argument's form in `command-history` (callint.c:780-782).
    fn history_form(self, eval: &Context) -> Value {
        match self.origin {
            ArgOrigin::Terminal | ArgOrigin::Invocation => quotify_arg(eval, self.value),
            ArgOrigin::Position(source) => {
                Value::list(vec![Value::symbol(<&'static str>::from(source))])
            }
        }
    }
}

/// Reads the arguments that a code string describes.
struct ArgumentReader<'roots> {
    call: InteractiveCall,
    events: InvokingEvents,
    prefix_arg: Value,
    /// The up event that a `k` or `K` discarded, for `U`.
    up_event: Option<Value>,
    /// GNU's `point_marker`.  Every `d`, `r` and `R` of the invocation
    /// shares it, and it follows edits until the arguments are converted.
    point_marker: Option<Value>,
    args: Vec<InteractiveArg>,
    rooted: &'roots mut RootedValues,
}

impl ArgumentReader<'_> {
    fn read_all(
        &mut self,
        eval: &mut Context,
        code: &[u8],
        recursive_minibuffers: Value,
    ) -> Result<ReadOnlySignal, Flow> {
        let (mut rest, read_only) = self.run_prefixes(eval, code)?;
        if recursive_minibuffers.is_truthy() {
            eval.try_specbind(intern("enable-recursive-minibuffers"), Value::T)?;
        }
        while let Some((&letter, after_letter)) = rest.split_first() {
            // GNU looks for the end of the prompt after the letter, but for
            // the next line from the letter on.  The two differ only for a
            // newline in place of a letter, and that is an error.
            let end = memchr::memchr(b'\n', after_letter).unwrap_or(after_letter.len());
            let prompt = self.prompt(eval, &after_letter[..end])?;
            let letter = CodeLetter::from_repr(letter)
                .ok_or_else(|| invalid_code_letter_error(eval, rest))?;
            self.read_letter(eval, letter, prompt)?;
            rest = after_letter.get(end + 1..).unwrap_or_default();
        }
        Ok(read_only)
    }

    /// The characters before the first code letter (callint.c:376-417).
    fn run_prefixes<'code>(
        &mut self,
        eval: &mut Context,
        code: &'code [u8],
    ) -> Result<(&'code [u8], ReadOnlySignal), Flow> {
        let mut rest = code;
        let mut read_only = ReadOnlySignal::Settled;
        while let Some((&prefix, after)) = rest.split_first() {
            match prefix {
                b'+' => {
                    return Err(c_error(
                        eval,
                        "`+' is not used in `interactive' for ordinary commands",
                    ));
                }
                b'*' => {
                    if eval
                        .visible_variable_value_or_nil("buffer-read-only")
                        .is_truthy()
                    {
                        match self.call.recording {
                            HistoryPolicy::WhenInputWasRead => barf_if_buffer_read_only(eval)?,
                            HistoryPolicy::Always => {
                                if after
                                    .iter()
                                    .any(|byte| !matches!(byte, b'r' | b'R' | b'p' | b'P' | b'\n'))
                                {
                                    barf_if_buffer_read_only(eval)?;
                                }
                                read_only = ReadOnlySignal::AfterRecording;
                            }
                        }
                    }
                }
                // "Ignore this for semi-compatibility with Lucid."
                b'-' => {}
                b'@' => self.select_event_window(eval)?,
                b'^' => {
                    CallintLispFunction::HandleShiftSelection.call(eval, vec![])?;
                }
                _ => break,
            }
            rest = after;
        }
        Ok((rest, read_only))
    }

    fn select_event_window(&mut self, eval: &mut Context) -> Result<(), Flow> {
        let Some(window) = self.events.next().and_then(event_window) else {
            return Ok(());
        };
        if let Some(id) = window.as_window_id().map(WindowId)
            && is_minibuffer_window(eval, id)
            && !eval.minibuffer_window_is_active(id)
        {
            return Err(c_error(
                eval,
                "Attempt to select inactive minibuffer window",
            ));
        }
        eval.run_hook_if_bound("mouse-leave-buffer-hook")?;
        window_cmds::builtin_select_window(eval, &[window, Value::NIL])?;
        Ok(())
    }

    /// GNU's `callint_message`: the prompt text formatted with the earlier
    /// arguments.
    fn prompt(&mut self, eval: &mut Context, text: &[u8]) -> EvalResult {
        let text = Value::heap_string(LispString::from_auto_emacs_bytes(text.to_vec()));
        self.rooted.keep(eval, text);
        let mut format_args = Vec::with_capacity(self.args.len() + 1);
        format_args.push(text);
        format_args.extend(self.args.iter().map(|arg| arg.shown));
        let prompt =
            builtins::dispatch_builtin_by_id(eval, WellKnown::FormatMessage.id(), format_args)
                .expect("format-message is a builtin")?;
        Ok(self.rooted.keep(eval, prompt))
    }

    fn push(&mut self, eval: &mut Context, arg: InteractiveArg) {
        self.rooted.keep(eval, arg.value);
        self.rooted.keep(eval, arg.shown);
        self.args.push(arg);
    }

    fn read_letter(
        &mut self,
        eval: &mut Context,
        letter: CodeLetter,
        prompt: Value,
    ) -> Result<(), Flow> {
        let arg = match letter {
            CodeLetter::FunctionName => self.read_symbol_of(eval, prompt, "fboundp")?,
            CodeLetter::Command => self.read_symbol_of(eval, prompt, "commandp")?,
            CodeLetter::ExistingBuffer => {
                let mut default = current_buffer(eval);
                if selected_window_is_minibuffer(eval)? {
                    default = crate::emacs_core::buffer_ops::other_buffer(eval, &[default])?;
                }
                let name = minibuffer::builtin_read_buffer(eval, &[prompt, default, Value::T])?;
                InteractiveArg::read(name, Value::NIL)
            }
            CodeLetter::Buffer => {
                let current = current_buffer(eval);
                let default = crate::emacs_core::buffer_ops::other_buffer(eval, &[current])?;
                let name = minibuffer::builtin_read_buffer(eval, &[prompt, default, Value::NIL])?;
                InteractiveArg::read(name, Value::NIL)
            }
            CodeLetter::Character => {
                put_prompt_face(eval, prompt)?;
                let character =
                    keyboard::builtin_read_char(eval, &[prompt, Value::NIL, Value::NIL])?;
                eval.set_current_message(None);
                // Meta characters are not characters (bug#8479).
                if !character.is_char() {
                    return Err(c_error(eval, "Non-character input-event"));
                }
                let shown = collections::builtin_char_to_string_1(character)?;
                InteractiveArg::read(character, shown)
            }
            CodeLetter::Point => {
                let point = self.set_point_marker(eval)?;
                InteractiveArg::position(point, PositionSource::Point)
            }
            CodeLetter::DirectoryName => {
                self.read_file_name(eval, prompt, FileNameKind::Directory)?
            }
            CodeLetter::ExistingFile => {
                self.read_file_name(eval, prompt, FileNameKind::Existing)?
            }
            CodeLetter::File => self.read_file_name(eval, prompt, FileNameKind::MayNotExist)?,
            CodeLetter::FileWithDirectoryDefault => {
                self.read_file_name(eval, prompt, FileNameKind::MayNotExistWithDirectoryDefault)?
            }
            CodeLetter::Ignore => InteractiveArg::of_invocation(Value::NIL),
            CodeLetter::KeySequence => {
                self.read_key_sequence(eval, prompt, KeySequenceKind::Look)?
            }
            CodeLetter::KeySequenceToDefine => {
                self.read_key_sequence(eval, prompt, KeySequenceKind::Define)?
            }
            CodeLetter::UpEvent => match self.up_event.take() {
                Some(event) => {
                    let sequence = Value::vector(vec![event]);
                    self.rooted.keep(eval, sequence);
                    let shown = key_description(eval, sequence)?;
                    InteractiveArg::read(sequence, shown)
                }
                None => InteractiveArg::read(Value::NIL, Value::NIL),
            },
            CodeLetter::InvokingEvent => {
                let Some(event) = self.events.next() else {
                    return Err(self.missing_event_error(eval));
                };
                self.events.advance(eval);
                InteractiveArg::of_invocation(event)
            }
            CodeLetter::Mark => {
                let mark = checked_mark(eval, "The mark is not set now")?;
                InteractiveArg::position(mark, PositionSource::Mark)
            }
            CodeLetter::StringWithInputMethod => {
                let text = minibuffer::builtin_read_string(
                    eval,
                    &[prompt, Value::NIL, Value::NIL, Value::NIL, Value::T],
                )?;
                InteractiveArg::read(text, Value::NIL)
            }
            CodeLetter::PrefixOrNumber if !self.prefix_arg.is_nil() => {
                InteractiveArg::of_invocation(numeric_prefix(self.prefix_arg))
            }
            CodeLetter::PrefixOrNumber | CodeLetter::Number => {
                let number = CallintLispFunction::ReadNumber.call(eval, vec![prompt])?;
                self.rooted.keep(eval, number);
                let shown = strings::builtin_number_to_string_1(eval, number)?;
                InteractiveArg::read(number, shown)
            }
            CodeLetter::RawPrefix => InteractiveArg::of_invocation(self.prefix_arg),
            CodeLetter::NumericPrefix => {
                InteractiveArg::of_invocation(numeric_prefix(self.prefix_arg))
            }
            CodeLetter::ActiveRegion => {
                let sources = [
                    PositionSource::UseRegionBeginning,
                    PositionSource::UseRegionEnd,
                ];
                if CallintLispFunction::UseRegionP.call(eval, vec![])?.is_nil() {
                    for source in sources {
                        self.push(eval, InteractiveArg::position(Value::NIL, source));
                    }
                    return Ok(());
                }
                return self.push_region(eval, sources);
            }
            CodeLetter::Region => {
                return self.push_region(
                    eval,
                    [PositionSource::RegionBeginning, PositionSource::RegionEnd],
                );
            }
            CodeLetter::String => {
                let text = minibuffer::builtin_read_string(eval, &[prompt])?;
                InteractiveArg::read(text, Value::NIL)
            }
            CodeLetter::Symbol => {
                let name = minibuffer::builtin_read_string(eval, &[prompt])?;
                self.intern_read_name(eval, name)?
            }
            CodeLetter::Variable => {
                let variable = minibuffer::builtin_read_variable(eval, &[prompt])?;
                InteractiveArg::read(variable, eval.last_minibuffer_string())
            }
            CodeLetter::Expression => {
                let form = CallintLispFunction::ReadMinibuffer.call(eval, vec![prompt])?;
                InteractiveArg::read(form, eval.last_minibuffer_string())
            }
            CodeLetter::EvaluatedExpression => {
                let value = CallintLispFunction::EvalMinibuffer.call(eval, vec![prompt])?;
                InteractiveArg::read(value, eval.last_minibuffer_string())
            }
            CodeLetter::CodingSystemWithPrefix if self.prefix_arg.is_nil() => {
                InteractiveArg::of_invocation(Value::NIL)
            }
            CodeLetter::CodingSystemWithPrefix => {
                let coding = minibuffer::builtin_read_non_nil_coding_system(eval, &[prompt])?;
                InteractiveArg::read(coding, eval.last_minibuffer_string())
            }
            CodeLetter::CodingSystem => {
                let coding = minibuffer::builtin_read_coding_system(eval, &[prompt])?;
                InteractiveArg::read(coding, eval.last_minibuffer_string())
            }
        };
        self.push(eval, arg);
        Ok(())
    }

    /// `a` and `C`: complete over the obarray, then intern the answer.
    fn read_symbol_of(
        &mut self,
        eval: &mut Context,
        prompt: Value,
        predicate: &'static str,
    ) -> Result<InteractiveArg, Flow> {
        let obarray = eval.visible_variable_value_or_nil("obarray");
        let name = minibuffer::builtin_completing_read(
            eval,
            &[prompt, obarray, Value::symbol(predicate), Value::T],
        )?;
        self.intern_read_name(eval, name)
    }

    fn intern_read_name(
        &mut self,
        eval: &mut Context,
        name: Value,
    ) -> Result<InteractiveArg, Flow> {
        self.rooted.keep(eval, name);
        let symbol = symbols::builtin_intern_slice(eval, &[name])?;
        Ok(InteractiveArg::read(symbol, name))
    }

    /// GNU `read_file_name` (callint.c:228-235).
    fn read_file_name(
        &mut self,
        eval: &mut Context,
        prompt: Value,
        kind: FileNameKind,
    ) -> Result<InteractiveArg, Flow> {
        let must_match = Value::symbol("lambda");
        let (default, must_match, initial, predicate) = match kind {
            FileNameKind::Directory => (
                eval.visible_variable_value_or_nil("default-directory"),
                must_match,
                Value::NIL,
                Value::symbol("file-directory-p"),
            ),
            FileNameKind::Existing => (Value::NIL, must_match, Value::NIL, Value::NIL),
            FileNameKind::MayNotExist => (Value::NIL, Value::NIL, Value::NIL, Value::NIL),
            FileNameKind::MayNotExistWithDirectoryDefault => (
                Value::NIL,
                Value::NIL,
                Value::unibyte_string(""),
                Value::NIL,
            ),
        };
        let name = CallintLispFunction::ReadFileName.call(
            eval,
            vec![prompt, Value::NIL, default, must_match, initial, predicate],
        )?;
        Ok(InteractiveArg::read(name, Value::NIL))
    }

    fn read_key_sequence(
        &mut self,
        eval: &mut Context,
        prompt: Value,
        kind: KeySequenceKind,
    ) -> Result<InteractiveArg, Flow> {
        let scope = eval.specpdl().len();
        eval.try_specbind_or_unwind_to(scope, intern("cursor-in-echo-area"), Value::T)?;
        let result = put_prompt_face(eval, prompt).and_then(|()| {
            let nil = Value::NIL;
            match kind {
                KeySequenceKind::Look => {
                    keyboard::builtin_read_key_sequence(eval, &[prompt, nil, nil, nil, nil, nil])
                }
                KeySequenceKind::Define => keyboard::builtin_read_key_sequence_vector(
                    eval,
                    &[prompt, nil, Value::T, nil, nil, nil],
                ),
            }
        });
        let sequence = eval.unbind_to_with_result(scope, result)?;
        self.rooted.keep(eval, sequence);
        let shown = key_description(eval, sequence)?;
        self.rooted.keep(eval, shown);
        self.discard_up_event(eval, sequence)?;
        Ok(InteractiveArg::read(sequence, shown))
    }

    /// "If the key sequence ends with a down-event, discard the following
    /// up-event."
    fn discard_up_event(&mut self, eval: &mut Context, sequence: Value) -> Result<(), Flow> {
        let length = builtins::builtin_length_1(eval, sequence)?
            .as_fixnum()
            .unwrap_or(0);
        let last = collections::builtin_aref_2(eval, sequence, Value::fixnum(length - 1))?;
        let head = if last.is_cons() {
            last.cons_car()
        } else {
            last
        };
        if !head.is_symbol(eval.symbol_mode()) {
            return Ok(());
        }
        let elements = symbols::builtin_internal_event_symbol_parse_modifiers(eval, &[head])?;
        let modifiers = builtins::builtin_cdr_1(eval, elements)?;
        if builtins::builtin_memq_2(eval, Value::symbol("down"), modifiers)?.is_truthy() {
            let event = keyboard::builtin_read_event(eval, &[Value::NIL, Value::NIL, Value::NIL])?;
            self.up_event = (!event.is_nil()).then(|| self.rooted.keep(eval, event));
        }
        Ok(())
    }

    fn missing_event_error(&self, eval: &Context) -> Flow {
        let command = match self.call.function.as_symbol_id(eval.symbol_mode()) {
            Some(symbol) => super::super::intern::resolve_sym(symbol),
            None => "command",
        };
        signal(
            "error",
            vec![Value::string(format!(
                "{command} must be bound to an event with parameters"
            ))],
        )
    }

    /// `set_marker_both (point_marker, Qnil, PT, PT_BYTE)`.
    fn set_point_marker(&mut self, eval: &mut Context) -> EvalResult {
        let point = Value::fixnum(point(eval)?);
        let point_marker = match self.point_marker {
            Some(marker) => marker,
            None => {
                let marker = marker::make_marker_value(None, None, false);
                self.rooted.keep(eval, marker);
                *self.point_marker.insert(marker)
            }
        };
        marker::builtin_set_marker_in_view(
            &mut eval.buffer_manager_view_mut(),
            &[point_marker, point],
        )
    }

    /// The region as two arguments, in order.
    fn push_region(
        &mut self,
        eval: &mut Context,
        [beginning, end]: [PositionSource; 2],
    ) -> Result<(), Flow> {
        let mark_marker = checked_mark(eval, "The mark is not set now, so there is no region")?;
        let point_marker = self.set_point_marker(eval)?;
        let point = point(eval)?;
        let mark = marker_position(eval, mark_marker)?;
        let first = if point < mark {
            point_marker
        } else {
            mark_marker
        };
        let last = if point > mark {
            point_marker
        } else {
            mark_marker
        };
        self.push(eval, InteractiveArg::position(first, beginning));
        self.push(eval, InteractiveArg::position(last, end));
        Ok(())
    }

    /// Record the command when the user was asked for an argument, or when
    /// RECORD-FLAG says so (callint.c:771-785).
    fn record(&mut self, eval: &mut Context) -> Result<(), Flow> {
        let asked = self
            .args
            .iter()
            .any(|arg| arg.origin == ArgOrigin::Terminal);
        if !asked && self.call.recording != HistoryPolicy::Always {
            return Ok(());
        }
        let forms = self
            .args
            .iter()
            .map(|arg| arg.history_form(eval))
            .collect::<Vec<_>>();
        self.call.add_to_command_history(eval, Value::list(forms))
    }

    /// The arguments as the command receives them: "If we used a marker to
    /// hold point, mark, or an end of the region, temporarily, convert it to
    /// an integer now."
    fn call_args(&self, eval: &Context) -> Result<Vec<Value>, Flow> {
        self.args
            .iter()
            .map(|arg| match arg.origin {
                ArgOrigin::Terminal | ArgOrigin::Invocation => Ok(arg.value),
                ArgOrigin::Position(source) => match source.passing() {
                    PositionPassing::Integer => marker_position(eval, arg.value).map(Value::fixnum),
                    PositionPassing::AsRead => Ok(arg.value),
                },
            })
            .collect()
    }

    /// Stop the point marker from following edits, unless the command
    /// receives it.
    fn release_point_marker(&self, eval: &mut Context, passed: &[Value]) {
        if let Some(marker) = self.point_marker
            && !passed.iter().any(|arg| arg.bits() == marker.bits())
        {
            let detached = marker::builtin_set_marker_in_view(
                &mut eval.buffer_manager_view_mut(),
                &[marker, Value::NIL],
            );
            debug_assert!(detached.is_ok(), "detaching a marker cannot fail");
        }
    }
}

fn numeric_prefix(raw: Value) -> Value {
    Value::fixnum(crate::emacs_core::prefix::prefix_numeric_value(&raw))
}

fn current_buffer(eval: &Context) -> Value {
    eval.edit
        .buffers
        .current_buffer_id()
        .map_or(Value::NIL, Value::make_buffer)
}

fn point(eval: &Context) -> Result<i64, Flow> {
    eval.edit
        .buffers
        .current_buffer()
        .map(|buffer| buffer.point_lisp_char_pos().as_i64())
        .ok_or_else(|| c_error(eval, "No current buffer"))
}

/// `marker_position` (marker.c), which signals for a marker in no buffer.
fn marker_position(eval: &Context, marker: Value) -> Result<i64, Flow> {
    marker::builtin_marker_position_1(&eval.edit.buffers, marker)?
        .as_fixnum()
        .ok_or_else(|| c_error(eval, "Marker does not point anywhere"))
}

/// GNU `check_mark` (callint.c:155-167), returning the buffer's own mark
/// marker.
fn checked_mark(eval: &mut Context, unset_message: &str) -> EvalResult {
    let mark = marker::builtin_mark_marker(&mut eval.edit.buffers)?;
    let buffer = marker::builtin_marker_buffer_in_buffers(&eval.edit.buffers, &[mark])?;
    if buffer.is_nil() || buffer.as_buffer_id() != eval.edit.buffers.current_buffer_id() {
        return Err(c_error(eval, unset_message));
    }
    let is_set = |name| eval.visible_variable_value_or_nil(name).is_truthy();
    if is_set("transient-mark-mode") && !is_set("mark-even-if-inactive") && !is_set("mark-active") {
        return Err(signal("mark-inactive", vec![]));
    }
    Ok(mark)
}

/// `MINI_WINDOW_P`.
fn is_minibuffer_window(eval: &Context, window: WindowId) -> bool {
    let frames = eval.frame_manager();
    frames.frame_list().into_iter().any(|frame| {
        frames
            .get(frame)
            .is_some_and(|frame| frame.minibuffer_window == Some(window))
    })
}

/// `BASE_EQ (selected_window, minibuf_window)`.
fn selected_window_is_minibuffer(eval: &mut Context) -> Result<bool, Flow> {
    let selected = window_cmds::builtin_selected_window(eval, &[])?;
    Ok(selected.as_window_id().map(WindowId) == eval.minibuf_window_id())
}

fn key_description(eval: &Context, sequence: Value) -> EvalResult {
    crate::emacs_core::builtins::keymaps::builtin_key_description(&[sequence], eval.symbol_mode())
}

/// "Prompt in `minibuffer-prompt' face."
fn put_prompt_face(eval: &mut Context, prompt: Value) -> Result<(), Flow> {
    let length = prompt
        .as_lisp_string()
        .map_or(0, |prompt| prompt.schars() as i64);
    textprop::builtin_put_text_property_5(
        eval,
        Value::fixnum(0),
        Value::fixnum(length),
        Value::symbol("face"),
        Value::symbol("minibuffer-prompt"),
        prompt,
    )?;
    Ok(())
}

/// The error for a letter with no meaning (callint.c:733-756).  REST starts
/// at the letter.
fn invalid_code_letter_error(eval: &Context, rest: &[u8]) -> Flow {
    // "If we have enough bytes left to treat the sequence as a character,
    // show that character's codepoint; otherwise show only its first byte."
    let letter = if rest.len() >= emacs_char::bytes_by_char_head(rest[0]) {
        emacs_char::string_char(rest).0.code()
    } else {
        u32::from(rest[0])
    };
    let style = eval.effective_text_quoting_style();
    let mut shown = [0; emacs_char::MAX_MULTIBYTE_LENGTH];
    let width = emacs_char::char_string(letter, &mut shown);
    // `doprnt' inserts the character as it is, whatever the quoting style.
    let mut message = requote_c_error_message("Invalid control letter `", style).into_bytes();
    message.extend_from_slice(&shown[..width]);
    message.extend_from_slice(
        requote_c_error_message(
            &format!("' (#o{letter:03o}, #x{letter:04x}) in interactive calling string"),
            style,
        )
        .as_bytes(),
    );
    signal(
        "error",
        vec![Value::heap_string(LispString::from_auto_emacs_bytes(
            message,
        ))],
    )
}

#[cfg(test)]
#[path = "tests/call_interactively_test.rs"]
mod tests;
