//! Terminal input Lisp entries (GNU keyboard.c read-char / read-event /
//! read-key-sequence, the input-mode setters and the read filters).
//!
//! These bodies bind the terminal/input layer, so they are R0 command-layer
//! entries (STAGE4 design §5) and live in core.  They read evaluator state
//! through `&mut Context` and drive it through the `KeyboardInputRuntime`
//! abstraction, which stays beside the reader in `emacs_core::reader`
//! because the minibuffer read bodies still use it.

use std::time::Duration;

use crate::emacs_core::error::{
    EvalResult, Flow, LispCondition, expect_args, expect_max_args, expect_min_args, signal,
};
use crate::emacs_core::eval::{Context, SpecpdlRootScopeState};
use crate::emacs_core::reader::KeyboardInputRuntime;
use crate::emacs_core::value::{Value, ValueKind};
use crate::emacs_core::wait::WaitContextExt;
use neovm_value::emacs_char::char_resolve_modifier_mask;
use neovm_value::system_vocab::input::{ReadCharInputMethod, ReadLimit};

fn event_to_int(event: &Value) -> Option<i64> {
    match event.kind() {
        ValueKind::Fixnum(n) => Some(n),
        _ => None,
    }
}

fn event_to_char(event: &Value) -> Option<char> {
    match event.kind() {
        ValueKind::Fixnum(c) => char::from_u32(c as u32),
        _ => None,
    }
}

fn expect_optional_prompt_string(args: &[Value]) -> Result<(), Flow> {
    if args.is_empty() || args[0].is_nil() || args[0].is_string() {
        return Ok(());
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("stringp"), args[0]],
    ))
}

/// The longest SECONDS that a deadline can hold; GNU `dtotimespec` saturates.
const LONGEST_READ_SECONDS: f64 = u32::MAX as f64;

/// When a read with this SECONDS argument ends. GNU `read_filtered_event`
/// tests `NUMBERP (seconds)` (src/keyboard.c:10613), which holds for a bignum
/// too; any other object means no limit.
fn read_limit(seconds: Option<&Value>) -> ReadLimit {
    let Some(seconds) = seconds.filter(|seconds| seconds.is_number()) else {
        return ReadLimit::Unlimited;
    };
    let seconds = match seconds.as_bignum() {
        Some(big) if *big < 0 => f64::NEG_INFINITY,
        Some(_) => f64::INFINITY,
        None => seconds.as_number_f64().unwrap_or_default(),
    };
    // False for a NaN as well, which GNU takes for no wait.
    let wait = if seconds > 0.0 {
        Duration::from_secs_f64(seconds.min(LONGEST_READ_SECONDS))
    } else {
        Duration::ZERO
    };
    ReadLimit::from_now(Some(wait))
}

/// What a caller of GNU `read_filtered_event` accepts: its arguments
/// NO_SWITCH_FRAME, ASCII_REQUIRED and ERROR_NONASCII, of which GNU uses only
/// these combinations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EventFilter {
    /// `read-event`.
    AnyEvent,
    /// Put frame switches off and read a character, taking a key such as
    /// `return` for the character it stands for.
    Character(OtherEvent),
}

/// What to do with an event that is no character.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OtherEvent {
    /// `read-char`.
    Signal,
    /// `read-char-exclusive`.
    Skip,
}

/// A read that puts frame switches off: it owns the switch and keeps it alive
/// while reading runs Lisp, which may collect.
struct FilteredRead<'eval> {
    eval: &'eval mut Context,
    roots: SpecpdlRootScopeState,
    delayed_switch_frame: Option<Value>,
}

impl<'eval> FilteredRead<'eval> {
    fn enter(eval: &'eval mut Context) -> Self {
        let roots = eval.save_specpdl_roots();
        Self {
            eval,
            roots,
            delayed_switch_frame: None,
        }
    }

    /// GNU keeps the last switch only, so its root replaces the one before.
    fn delay(&mut self, switch_frame: Value) {
        self.eval.restore_specpdl_roots(self.roots);
        self.eval.push_specpdl_root(switch_frame);
        self.delayed_switch_frame = Some(switch_frame);
    }

    /// The read succeeded, so the switch is the next event. A read that ends
    /// in an error drops this value instead: GNU signals before it puts the
    /// switch back, and so loses it.
    fn succeed<T>(mut self, outcome: T) -> T {
        self.eval
            .restore_delayed_selection_event(&mut self.delayed_switch_frame);
        outcome
    }
}

impl Drop for FilteredRead<'_> {
    fn drop(&mut self) {
        self.eval.restore_specpdl_roots(self.roots);
    }
}

/// GNU `read_filtered_event` (src/keyboard.c:10587-10700). ARGS are the
/// arguments of the Lisp function: PROMPT, INHERIT-INPUT-METHOD and SECONDS.
/// None means that no event came within SECONDS.
fn read_filtered_event(
    eval: &mut Context,
    filter: EventFilter,
    args: &[Value],
) -> Result<Option<Value>, Flow> {
    let input_method = if args.get(1).is_some_and(|inherit| inherit.is_truthy()) {
        ReadCharInputMethod::Apply
    } else {
        ReadCharInputMethod::Skip
    };
    let limit = read_limit(args.get(2));
    let mut read = FilteredRead::enter(eval);
    loop {
        let Some(event) = read
            .eval
            .read_char_for_filtered_event(limit, input_method)?
        else {
            return Ok(read.succeed(None));
        };
        if event.is_buffer() {
            continue;
        }
        let EventFilter::Character(other) = filter else {
            return Ok(read.succeed(Some(event)));
        };
        if read.eval.event_switches_frame(&event) {
            read.delay(event);
            continue;
        }
        if event.is_fixnum() {
            return Ok(read.succeed(Some(event)));
        }
        if let Some(character) = read.eval.character_of_key_symbol(&event) {
            return Ok(read.succeed(Some(Value::fixnum(character))));
        }
        match other {
            OtherEvent::Skip => {}
            OtherEvent::Signal => {
                read.eval.replace_unread_command_event_with_singleton(event);
                return Err(signal(
                    "error",
                    vec![Value::string("Non-character input-event")],
                ));
            }
        }
    }
}

/// The common start of `read-char`, `read-event` and `read-char-exclusive`:
/// GNU checks `inhibit-interaction`, then shows the prompt.
fn begin_event_read(eval: &mut Context, name: &'static str, args: &[Value]) -> Result<(), Flow> {
    crate::emacs_core::minibuffer::barf_if_interaction_inhibited(eval)?;
    expect_max_args(name, args, 3)?;
    expect_optional_prompt_string(args)?;
    display_read_prompt(eval, args);
    Ok(())
}

fn read_character(
    eval: &mut Context,
    name: &'static str,
    other: OtherEvent,
    args: &[Value],
) -> EvalResult {
    begin_event_read(eval, name, args)?;
    let event = read_filtered_event(eval, EventFilter::Character(other), args)?;
    Ok(event
        .and_then(|event| event.as_fixnum())
        .map_or(Value::NIL, |character| {
            Value::fixnum(char_resolve_modifier_mask(character))
        }))
}

pub(crate) fn read_key_sequence_options_from_args(
    args: &[Value],
) -> neovm_value::system_vocab::input::ReadKeySequenceOptions {
    // GNU `Fread_key_sequence`/`Fread_key_sequence_vector` signature
    // (keyboard.c:11935) is
    //   (PROMPT CONTINUE-ECHO DONT-DOWNCASE-LAST CAN-RETURN-SWITCH-FRAME ...).
    // Arg 1 (CONTINUE-ECHO) governs whether the previous command's
    // `this-command-keys` is preserved (non-nil) or cleared for a fresh
    // sequence (nil); `read-key` (subr.el) passes nil here and relies on the
    // clear so its idle-timer `(this-command-keys-vector)` probe is empty.
    neovm_value::system_vocab::input::ReadKeySequenceOptions::new(
        args.first().copied().unwrap_or(Value::NIL),
        args.get(1).is_some_and(|v| v.is_truthy()),
        args.get(2).is_some_and(|v| v.is_truthy()),
        args.get(3).is_some_and(|v| v.is_truthy()),
    )
}

fn read_key_sequence_string_result(keys: &[Value]) -> Value {
    let mut chars_only = true;
    let mut s = String::new();
    for key in keys {
        if let Some(c) = event_to_char(key) {
            s.push(c);
        } else {
            chars_only = false;
            break;
        }
    }
    if chars_only {
        Value::string(s)
    } else {
        read_key_sequence_vector_result(keys)
    }
}

fn read_key_sequence_vector_result(keys: &[Value]) -> Value {
    Value::vector(
        keys.iter()
            .map(|key| event_to_int(key).map(Value::fixnum).unwrap_or(*key))
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// 10. input-pending-p
// ---------------------------------------------------------------------------

/// `(input-pending-p &optional CHECK-TIMERS)`
///
/// Return non-nil when unread input, staged host input, or `quit-flag` is pending.
/// `CHECK-TIMERS` is accepted and fires due timers before checking.
fn input_pending_now(ctx: &crate::emacs_core::eval::Context) -> bool {
    ctx.has_pending_requeued_events()
        || ctx.has_pending_command_input_for_query()
        || !ctx.quit_flag_value().is_nil()
}

pub(crate) fn builtin_input_pending_p(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("input-pending-p", &args, 1)?;
    ctx.sync_keyboard_terminal_owner();
    ctx.service_input_pending_without_timers()?;

    if input_pending_now(ctx) {
        return Ok(Value::T);
    }

    if args.first().is_some_and(|v| v.is_truthy()) {
        // GNU `input-pending-p' can run due timers here, but it does not
        // force a redisplay the way `detect_input_pending_run_timers' does.
        ctx.service_input_pending_with_timers()?;
    }

    Ok(Value::bool_val(input_pending_now(ctx)))
}

// ---------------------------------------------------------------------------
// 11. discard-input
// ---------------------------------------------------------------------------

/// `(discard-input)`
///
/// Discard pending input and end the keyboard macro being defined.
pub(crate) fn builtin_discard_input(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("discard-input", &args, 0)?;
    ctx.discard_input();
    Ok(Value::NIL)
}

// ---------------------------------------------------------------------------
// 11b. insert-special-event
// ---------------------------------------------------------------------------

/// `(insert-special-event EVENT)` -> nil
///
/// Insert EVENT into the low-level special-event queue, so that the next
/// key-reading operation handles it through `special-event-map` instead of
/// returning it as ordinary user input.
///
/// Mirrors GNU `Finsert_special_event` at
/// `src/keyboard.c:12060`:
///
///   DEFUN ("insert-special-event", Finsert_special_event, ...)
///     (Lisp_Object event)
///   {
///     CHECK_CONS (event);
///     if (NILP (access_keymap (... Vspecial_event_map ..., event, ...)))
///       signal_error ("Invalid event kind", XCAR (event));
///     kbd_buffer_store_event (&ie);
///     return Qnil;
///   }
///
/// GNU pushes into the kernel kbd_buffer (which is a ring of
/// `struct input_event` records) so the event is delivered via the
/// same special-event path as hardware input. Neomacs keeps this queue in the
/// keyboard runtime (`unread_events`), not in `unread-command-events`: callers
/// like file notification rely on `read-event` consuming the event internally
/// and running the `special-event-map` handler.
///
/// Keyboard audit Finding 16 in
/// `drafts/keyboard-command-loop-audit.md`.
pub(crate) fn builtin_insert_special_event(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("insert-special-event", &args, 1)?;
    let event = args[0];
    if !event.is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), event],
        ));
    }
    if ctx.special_event_binding(&event).is_none() {
        return Err(signal(
            "error",
            vec![Value::string("Invalid event kind"), event.cons_car()],
        ));
    }
    ctx.queue_special_event(event);
    Ok(Value::NIL)
}

// ---------------------------------------------------------------------------
// 12. current-input-mode / set-input-mode
// ---------------------------------------------------------------------------

/// `(current-input-mode)` -> `(INTERRUPT FLOW META QUIT)`
pub(crate) fn builtin_current_input_mode(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("current-input-mode", &args, 0)?;
    let (interrupt, flow, meta, quit) = ctx.current_input_mode_tuple();
    Ok(Value::list(vec![
        Value::bool_val(interrupt),
        Value::bool_val(flow),
        Value::bool_val(meta),
        Value::fixnum(quit),
    ]))
}

/// `(set-input-mode INTERRUPT FLOW META QUIT)`
///
/// Batch-compatible behavior currently tracks INTERRUPT plus Lisp-visible
/// QUIT while leaving FLOW/META fixed.
pub(crate) fn builtin_set_input_mode(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("set-input-mode", &args, 3)?;
    expect_max_args("set-input-mode", &args, 4)?;
    eval.set_input_mode_interrupt(args[0].is_truthy());
    if let Some(quit) = args.get(3).copied()
        && !quit.is_nil()
    {
        set_quit_char_in_context(eval, quit)?;
    }
    Ok(Value::NIL)
}

// ---------------------------------------------------------------------------
// 13. input mode helper setters
// ---------------------------------------------------------------------------

/// `(set-input-interrupt-mode INTERRUPT)`
pub(crate) fn builtin_set_input_interrupt_mode(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("set-input-interrupt-mode", &args, 1)?;
    eval.set_input_mode_interrupt(args[0].is_truthy());
    Ok(Value::NIL)
}

pub(crate) fn builtin_read_key_sequence_in_runtime(
    runtime: &mut impl KeyboardInputRuntime,
    args: &[Value],
) -> Result<Option<Value>, Flow> {
    expect_min_args("read-key-sequence", args, 1)?;
    expect_max_args("read-key-sequence", args, 6)?;
    expect_optional_prompt_string(args)?;

    if runtime.peek_unread_command_event().is_some() {
        let (keys, _binding) =
            runtime.read_key_sequence_blocking(read_key_sequence_options_from_args(args))?;
        return Ok(Some(read_key_sequence_string_result(&keys)));
    }

    Ok(None)
}

pub(crate) fn builtin_read_key_sequence_vector_in_runtime(
    runtime: &mut impl KeyboardInputRuntime,
    args: &[Value],
) -> Result<Option<Value>, Flow> {
    expect_min_args("read-key-sequence-vector", args, 1)?;
    expect_max_args("read-key-sequence-vector", args, 6)?;
    expect_optional_prompt_string(args)?;

    if runtime.peek_unread_command_event().is_some() {
        let (keys, _binding) =
            runtime.read_key_sequence_blocking(read_key_sequence_options_from_args(args))?;
        return Ok(Some(read_key_sequence_vector_result(&keys)));
    }

    Ok(None)
}

/// `(set-input-meta-mode META)`
///
/// Batch-compatible behavior: accepts GNU-compatible optional TERMINAL and returns nil.
pub(crate) fn builtin_set_input_meta_mode(args: &[Value]) -> EvalResult {
    expect_min_args("set-input-meta-mode", &args, 1)?;
    expect_max_args("set-input-meta-mode", &args, 2)?;
    Ok(Value::NIL)
}

/// `(set-output-flow-control FLOW)`
///
/// Batch-compatible behavior: accepts one argument and returns nil.
pub(crate) fn builtin_set_output_flow_control(args: &[Value]) -> EvalResult {
    expect_min_args("set-output-flow-control", &args, 1)?;
    expect_max_args("set-output-flow-control", &args, 2)?;
    Ok(Value::NIL)
}

/// `(set-quit-char CHAR)`
///
fn set_quit_char_in_context(eval: &mut Context, quit: Value) -> EvalResult {
    // GNU `Fset_quit_char` (`src/keyboard.c:12923-12927`): when there is no
    // controlling tty, return nil immediately before validating QUIT.
    if !crate::emacs_core::terminal::pure::has_controlling_tty() {
        return Ok(Value::NIL);
    }
    let Some(quit) = quit.as_fixnum() else {
        return Err(signal(
            "error",
            vec![Value::string("QUIT must be an ASCII character")],
        ));
    };
    if !(0..=0o400).contains(&quit) {
        return Err(signal(
            "error",
            vec![Value::string("QUIT must be an ASCII character")],
        ));
    }

    eval.set_quit_char(quit);
    Ok(Value::NIL)
}

/// GNU-compatible quit-char setter for the current evaluator.
pub(crate) fn builtin_set_quit_char(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("set-quit-char", &args, 1)?;
    set_quit_char_in_context(eval, args[0])
}

// ---------------------------------------------------------------------------
// 14. waiting-for-user-input-p
// ---------------------------------------------------------------------------

/// `(waiting-for-user-input-p)`
///
/// Batch-mode compatibility: always returns nil.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_waiting_for_user_input_p(args: &[Value]) -> EvalResult {
    expect_args("waiting-for-user-input-p", &args, 0)?;
    Ok(Value::NIL)
}

pub(crate) use neovm_eval::emacs_core::builtins::builtin_waiting_for_user_input_p_ctx;

// ---------------------------------------------------------------------------
// 17. read-char
// ---------------------------------------------------------------------------

/// `(read-char &optional PROMPT INHERIT-INPUT-METHOD SECONDS)`
///
/// Read a character from the command input (keyboard or macro).
/// Return nil when none came within SECONDS.
/// GNU `read_char` (keyboard.c) displays a non-nil string PROMPT in the echo
/// area for the duration of the read. Mirror that so prompts such as
/// `perform-replace`'s `(read-key "Query replacing ...: (? for help) ")` are
/// visible while waiting for the key. A nil/omitted or empty prompt shows
/// nothing (GNU only echoes a non-empty string prompt).
pub(crate) fn display_read_prompt(eval: &mut Context, args: &[Value]) {
    if let Some(prompt) = args.first().and_then(|v| eval.lisp_string(*v))
        && !prompt.is_empty()
    {
        eval.set_current_message(Some(prompt.clone()));
    }
}

pub(crate) fn builtin_read_char(eval: &mut Context, args: &[Value]) -> EvalResult {
    read_character(eval, "read-char", OtherEvent::Signal, args)
}

/// `(read-key &optional PROMPT)`
///
/// Read a key from the command input.
/// In batch mode, returns next `unread-command-events` event, else nil.
/// In interactive mode, blocks on the input channel via `read_char()`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_read_key(eval: &mut Context, args: &[Value]) -> EvalResult {
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![Value::symbol("read-key"), Value::fixnum(args.len() as i64)],
        ));
    }
    expect_optional_prompt_string(&args)?;

    // 1. Check unread-command-events first
    if let Some(event) = eval.pop_unread_command_event() {
        eval.record_nonmenu_input_event(event);
        eval.set_read_command_keys(vec![event]);
        if let Some(n) = event_to_int(&event) {
            return Ok(Value::fixnum(n));
        }
        return Ok(event);
    }

    // 2. Interactive mode: block on input channel
    if eval.has_host_input() {
        let event = eval.read_char()?;
        eval.record_nonmenu_input_event(event);
        eval.set_read_command_keys(vec![event]);
        if let Some(n) = event_to_int(&event) {
            return Ok(Value::fixnum(n));
        }
        return Ok(event);
    }

    // 3. Batch mode: no input
    eval.restart_command_keys();
    Ok(Value::NIL)
}

// ---------------------------------------------------------------------------
// 18. read-key-sequence
// ---------------------------------------------------------------------------

/// `(read-key-sequence PROMPT &optional ...)`
///
/// Read a sequence of keystrokes that forms a complete key binding.
/// In batch mode, consumes one queued event. In interactive mode, uses the
/// evaluator's `read_key_sequence()` to accumulate keys through prefix keymaps.
pub(crate) fn builtin_read_key_sequence(eval: &mut Context, args: &[Value]) -> EvalResult {
    if let Some(value) = builtin_read_key_sequence_in_runtime(eval, &args)? {
        return Ok(value);
    }

    finish_read_key_sequence_in_eval(eval, &args)
}

pub(crate) fn finish_read_key_sequence_in_eval(eval: &mut Context, args: &[Value]) -> EvalResult {
    finish_read_key_sequence_interactive_in_runtime(eval, read_key_sequence_options_from_args(args))
}

pub(crate) fn finish_read_key_sequence_interactive_in_runtime(
    runtime: &mut impl KeyboardInputRuntime,
    options: neovm_value::system_vocab::input::ReadKeySequenceOptions,
) -> EvalResult {
    let (keys, _binding) = runtime.read_key_sequence_blocking(options)?;
    let mut chars_only = true;
    let mut s = String::new();
    for k in &keys {
        if let Some(c) = event_to_char(k) {
            s.push(c);
        } else {
            chars_only = false;
            break;
        }
    }
    if chars_only {
        return Ok(Value::string(s));
    }
    Ok(Value::vector(keys))
}

/// `(read-key-sequence-vector PROMPT)`
///
/// Batch mode: returns next `unread-command-events` event as a single-element
/// vector when present, otherwise an empty vector.
pub(crate) fn builtin_read_key_sequence_vector(eval: &mut Context, args: &[Value]) -> EvalResult {
    if let Some(value) = builtin_read_key_sequence_vector_in_runtime(eval, &args)? {
        return Ok(value);
    }
    finish_read_key_sequence_vector_interactive_in_runtime(
        eval,
        read_key_sequence_options_from_args(&args),
    )
}

pub(crate) fn finish_read_key_sequence_vector_interactive_in_runtime(
    runtime: &mut impl KeyboardInputRuntime,
    options: neovm_value::system_vocab::input::ReadKeySequenceOptions,
) -> EvalResult {
    let (keys, _binding) = runtime.read_key_sequence_blocking(options)?;
    Ok(Value::vector(keys))
}

/// `(read-event &optional PROMPT INHERIT-INPUT-METHOD SECONDS)`
///
/// Read an event from the command input.
pub(crate) fn builtin_read_event(eval: &mut Context, args: &[Value]) -> EvalResult {
    begin_event_read(eval, "read-event", args)?;
    Ok(read_filtered_event(eval, EventFilter::AnyEvent, args)?.unwrap_or(Value::NIL))
}

/// `(read-char-exclusive &optional PROMPT INHERIT-INPUT-METHOD SECONDS)`
///
/// Read a character from the command input and ignore other events.
pub(crate) fn builtin_read_char_exclusive(eval: &mut Context, args: &[Value]) -> EvalResult {
    read_character(eval, "read-char-exclusive", OtherEvent::Skip, args)
}
