//! The echo of a key sequence and of a prefix argument in the echo area:
//! GNU `echo_update`, `echo_add_key`, `echo_dash` and `echo_now`
//! (`src/keyboard.c:484-664`).

use super::{
    ECHO_KEYSTROKES, ECHO_KEYSTROKES_HELP, KeyEchoContinuation, KeyEchoState,
    KeySequenceReadOutcome, LAST_NONMENU_EVENT, ReadKeySequenceOptions, help_event_echo_suffix,
};
use crate::emacs_core::builtins::keymaps::builtin_single_key_description;
use crate::emacs_core::eval::Context;
use neovm_value::error::Flow;
use neovm_value::gc_trace::GcTrace;
use neovm_value::heap_types::LispString;
use neovm_value::intern::{WellKnown, intern};
use neovm_value::value::Value;
use std::time::{Duration, Instant};

fn empty() -> LispString {
    LispString::from_unibyte(Vec::new())
}

impl Context {
    /// GNU `echo_now` for a keyboard that does not echo yet: show PROMPT, the
    /// prefix argument and the pending keys, and invite the user to type more.
    #[doc(hidden)]
    pub fn start_key_echo(&mut self, prompt: Option<LispString>) -> Result<(), Flow> {
        self.with_rooted_echo_prompt(prompt, |ctx, prompt| {
            let text = ctx.key_echo_text(prompt.as_ref())?;
            let text = match ctx.dashed_key_echo(prompt.as_ref(), &text)? {
                Some(dashed) => dashed,
                None => text,
            };
            ctx.show_key_echo(prompt, text);
            Ok(())
        })
    }

    /// GNU `echo_update`: if the keyboard echoes, show the keys as they are
    /// now. This drops the dash and the help hint of `echo_dash`.
    #[doc(hidden)]
    pub fn update_key_echo(&mut self) -> Result<(), Flow> {
        let KeyEchoState::Immediate(echo) = &self.command_loop.keyboard.kboard.key_echo_state
        else {
            return Ok(());
        };
        let prompt = echo.prompt.clone();
        self.with_rooted_echo_prompt(prompt, |ctx, prompt| {
            let text = ctx.key_echo_text(prompt.as_ref())?;
            ctx.show_key_echo(prompt, text);
            Ok(())
        })
    }

    /// The keyboard records EVENT as a command key: the echo may go on when
    /// the next read starts, except after a mouse movement (GNU `read_char`,
    /// `src/keyboard.c:3369-3375`). Every reader that records keys calls this.
    pub(super) fn let_key_echo_go_on(&mut self, event: Value) {
        if !self.is_mouse_movement(event) {
            self.command_loop.keyboard.kboard.key_echo_continuation = KeyEchoContinuation::GoesOn;
        }
    }

    /// What GNU `read_char` does with an echo before it waits
    /// (`src/keyboard.c:2730-2763`): "Message turns off echoing unless more
    /// keystrokes turn it on again." The prompt of `describe-key` ends this
    /// way, so the keys typed after it stand alone.
    pub(super) fn resume_key_echo(&mut self) -> Result<(), Flow> {
        match self.command_loop.keyboard.kboard.key_echo_continuation {
            KeyEchoContinuation::Ends if self.current_message_value().is_some() => {
                self.cancel_key_echo_state();
                Ok(())
            }
            KeyEchoContinuation::Ends | KeyEchoContinuation::GoesOn => self.dash_key_echo(),
        }
    }

    /// GNU `echo_dash`: if the keyboard echoes, end its text with a dash, "so
    /// that it serves as a mini-prompt for the very next character".
    #[doc(hidden)]
    pub fn dash_key_echo(&mut self) -> Result<(), Flow> {
        let KeyEchoState::Immediate(echo) = &self.command_loop.keyboard.kboard.key_echo_state
        else {
            return Ok(());
        };
        let (prompt, text) = (echo.prompt.clone(), echo.text.clone());
        self.with_rooted_echo_prompt(prompt, |ctx, prompt| {
            if let Some(dashed) = ctx.dashed_key_echo(prompt.as_ref(), &text)? {
                ctx.show_key_echo(prompt, dashed);
            }
            Ok(())
        })
    }

    /// Read a key sequence and echo all of it, as GNU `read_key_sequence` does
    /// before it returns (`src/keyboard.c:11888-11898`). A rejected menu has
    /// no keys to echo.
    pub(super) fn read_echoed_key_sequence(
        &mut self,
        options: ReadKeySequenceOptions,
    ) -> Result<KeySequenceReadOutcome, Flow> {
        let outcome = self.read_key_sequence_inner(options)?;
        match &outcome {
            KeySequenceReadOutcome::MenuRejected => return Ok(outcome),
            KeySequenceReadOutcome::Sequence { keys, binding } => {
                let roots = self.save_vm_roots();
                for value in keys
                    .iter()
                    .copied()
                    .chain([binding.original(), binding.executed()])
                {
                    self.push_vm_frame_root(value);
                }
                let echoed = self.update_key_echo();
                self.restore_vm_roots(roots);
                echoed?;
            }
            KeySequenceReadOutcome::KeyboardMacroIterationEnd
            | KeySequenceReadOutcome::InputEnd => {
                self.update_key_echo()?;
            }
        }
        Ok(outcome)
    }

    /// What `command_loop_1` does with the echo once a command is done
    /// (GNU `src/keyboard.c:1587-1595`): a prefix argument stays on display,
    /// anything else ends the echo.
    #[doc(hidden)]
    pub fn finish_command_key_echo(&mut self) -> Result<(), Flow> {
        let KeyEchoState::Immediate(echo) = &self.command_loop.keyboard.kboard.key_echo_state
        else {
            return Ok(());
        };
        let prompt = echo.prompt.clone();
        self.with_rooted_echo_prompt(prompt, |ctx, prompt| {
            if ctx.prefix_command_echo()?.is_some() {
                ctx.start_key_echo(prompt)
            } else {
                ctx.cancel_key_echo_state();
                Ok(())
            }
        })
    }

    /// When a read without a time limit shall start to echo: GNU `read_char`
    /// waits `echo-keystrokes` seconds if keys or a prefix argument are
    /// pending and the echo area is free (`src/keyboard.c:2854-2892`). Timed
    /// reads and keyboard macros never start one.
    #[doc(hidden)]
    pub fn delayed_key_echo_deadline(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Option<Instant>, Flow> {
        if timeout.is_some() || !self.key_echo_may_start()? {
            return Ok(None);
        }
        Ok(self
            .echo_keystrokes_delay()
            .and_then(|delay| Instant::now().checked_add(delay)))
    }

    /// Echo the keys at once if the last one was a mouse event: "we are
    /// probably about to display a menu, and we don't want to delay before
    /// doing so" (GNU `read_char`, `src/keyboard.c:2874-2878`). An event that
    /// waits to be read again comes before any echo.
    pub(super) fn echo_keys_before_mouse_menu(&mut self) -> Result<(), Flow> {
        let after_mouse_event = self
            .eval_symbol_by_id(LAST_NONMENU_EVENT.id())
            .is_ok_and(Value::is_cons);
        let unread = self
            .eval_symbol_by_id(WellKnown::UnreadCommandEvents.id())
            .is_ok_and(Value::is_cons);
        if after_mouse_event
            && !unread
            && self.key_echo_may_start()?
            && self.echo_keystrokes_delay().is_some()
        {
            self.start_key_echo(None)?;
            self.redisplay()?;
        }
        Ok(())
    }

    /// Whether a read may start an echo: keys or a prefix argument are
    /// pending, and neither the minibuffer nor a message uses the echo area.
    fn key_echo_may_start(&mut self) -> Result<bool, Flow> {
        if self.active_minibuffer_window_id().is_some()
            || !self.keyboard_input_is_interactive()
            || self.command_loop.keyboard.kboard.key_echo_state != KeyEchoState::Inactive
            || self.current_message_value().is_some()
        {
            return Ok(false);
        }
        Ok(!self.command_loop.command_keys().all().is_empty()
            || self.prefix_command_echo()?.is_some())
    }

    /// GNU `echo_keystrokes_p`, with the delay that it allows.
    pub(super) fn echo_keystrokes_delay(&self) -> Option<Duration> {
        self.eval_symbol_by_id(ECHO_KEYSTROKES.id())
            .ok()?
            .as_number_f64()
            .filter(|seconds| *seconds > 0.0)
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
    }

    /// The description of the prefix argument typed so far. simple.el defines
    /// the function; a runtime without it has no prefix commands either.
    fn prefix_command_echo(&mut self) -> Result<Option<LispString>, Flow> {
        let function = Value::symbol("internal-echo-keystrokes-prefix");
        if !self.function_value_is_callable(&function) {
            return Ok(None);
        }
        let prefix = self.apply(function, Vec::new())?;
        Ok(self.lisp_string(prefix).cloned())
    }

    /// The text that `echo_update` builds: PROMPT, the prefix argument and the
    /// keys of the command so far.
    fn key_echo_text(&mut self, prompt: Option<&LispString>) -> Result<LispString, Flow> {
        let prefix = self.prefix_command_echo()?;
        let mut text = match (prompt, prefix) {
            (Some(prompt), Some(prefix)) => prompt.concat(&prefix),
            (Some(prompt), None) => prompt.clone(),
            (None, Some(prefix)) => prefix,
            (None, None) => empty(),
        };
        for key in self.command_loop.command_keys().all().to_vec() {
            if !self.is_mouse_movement(key) {
                text = self.key_echo_with_key(&text, key)?;
            }
        }
        Ok(text)
    }

    /// Whether EVENT has parameters and its head is of the kind
    /// `mouse-movement`.
    pub(super) fn is_mouse_movement(&self, event: Value) -> bool {
        let mode = self.symbol_mode();
        event.is_cons()
            && event.cons_car().as_symbol_id(mode).is_some_and(|head| {
                self.obarray
                    .get_property_id(head, intern("event-kind"))
                    .is_some_and(|kind| kind.is_symbol_named("mouse-movement", mode))
            })
    }

    /// GNU `echo_add_key`: TEXT with the description of KEY at its end.
    fn key_echo_with_key(&self, text: &LispString, key: Value) -> Result<LispString, Flow> {
        let mode = self.symbol_mode();
        let head = if key.is_cons() { key.cons_car() } else { key };
        let key = if let Some(name) = head.as_symbol_lisp_string(mode) {
            name.clone()
        } else if head.is_fixnum() {
            let name = builtin_single_key_description(&[head], mode)?;
            self.lisp_string(name).cloned().unwrap_or_else(empty)
        } else {
            empty()
        };
        Ok(if !text.is_empty() {
            text.concat(&LispString::from_unibyte(b" ".to_vec()))
                .concat(&key)
        } else if self.event_matches_help_char(&head) {
            key.concat(&help_event_echo_suffix())
        } else {
            key
        })
    }

    /// TEXT as GNU `echo_dash` ends it, or `None` if it leaves TEXT alone.
    fn dashed_key_echo(
        &mut self,
        prompt: Option<&LispString>,
        text: &LispString,
    ) -> Result<Option<LispString>, Flow> {
        // "Do nothing if we just printed a prompt."
        if prompt.is_some_and(|prompt| prompt.schars() == text.schars()) {
            return Ok(None);
        }
        let help = self
            .eval_symbol_by_id(ECHO_KEYSTROKES_HELP.id())
            .unwrap_or(Value::NIL)
            .is_truthy();
        // "Do nothing if we have already put a dash at the end", or a help
        // message. An ASCII byte is a whole character in both encodings.
        match text.as_bytes() {
            [.., previous, b'-'] if *previous != b' ' => return Ok(None),
            [.., b'p', b')'] if help => return Ok(None),
            _ => {}
        }
        let dashed = text.concat(&LispString::from_unibyte(b"-".to_vec()));
        let function = Value::symbol("help--append-keystrokes-help");
        if !help || !self.function_value_is_callable(&function) {
            return Ok(Some(dashed));
        }
        let with_help = self.apply(function, vec![Value::heap_string(dashed.clone())])?;
        Ok(Some(self.lisp_string(with_help).cloned().unwrap_or(dashed)))
    }

    /// Show TEXT and remember that the keyboard echoes.
    /// `set_current_message` ends any echo, so the state comes after it.
    fn show_key_echo(&mut self, prompt: Option<LispString>, text: LispString) {
        let continuation = self.command_loop.keyboard.kboard.key_echo_continuation;
        self.set_current_message((!text.is_empty()).then(|| text.clone()));
        let kboard = &mut self.command_loop.keyboard.kboard;
        kboard.key_echo_state = KeyEchoState::immediate(prompt, text);
        kboard.key_echo_continuation = continuation;
    }

    /// Call BODY with PROMPT, whose text properties stay rooted while Lisp
    /// that BODY calls may replace the keyboard's own copy.
    fn with_rooted_echo_prompt<R>(
        &mut self,
        prompt: Option<LispString>,
        body: impl FnOnce(&mut Self, Option<LispString>) -> R,
    ) -> R {
        let roots = self.save_vm_roots();
        if let Some(prompt) = &prompt {
            prompt.trace_roots_with(&mut |value| self.push_vm_frame_root(value));
        }
        let result = body(self, prompt);
        self.restore_vm_roots(roots);
        result
    }
}
