//! Windows console (`w32console`) state and Lisp primitives.
//!
//! Mirrors GNU Emacs 31.1 (`a360712c9d`) `src/w32console.c`:
//! - `w32_use_virtual_terminal` (`src/w32console.c:81`, `:633-658`)
//! - `char_attr_normal`, `fg_normal`, `bg_normal` (`src/w32console.c:66-70`, `:1082-1084`)
//! - `w32-use-virtual-terminal-p` (`src/w32console.c:1208-1213`)
//! - `get-screen-color` (`src/w32console.c:1172-1189`)
//! - `set-screen-color` (`src/w32console.c:1144-1170`)
//!
//! The pure state machine and builtin implementations compile on every target
//! so unit tests exercise them on Linux/macOS too; Lisp subr registration in
//! `display_subrs` is gated to `#[cfg(windows)]` to match GNU `WINDOWSNT`.

use neovm_eval::emacs_core::builtins::expect_wholenump;
use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::{EvalResult, expect_args, expect_args_range, expect_max_args};
use neovm_value::value::Value;
use std::sync::Mutex;

/// Whether Windows console virtual terminal sequence processing is enabled.
///
/// Mirrors GNU `w32_use_virtual_terminal` (`src/w32console.c:81`, `:633-658`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum W32VirtualTerminalMode {
    Enabled,
    Disabled,
}

impl W32VirtualTerminalMode {
    #[must_use]
    pub const fn from_enabled(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }

    #[must_use]
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

/// Which color register `get-screen-color` / `set-screen-color` addresses.
///
/// Mirrors the optional `VTP` parameter of GNU `Fget_screen_color` and
/// `Fset_screen_color` (`src/w32console.c:1144-1189`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum W32ScreenColorScope {
    /// Legacy Win32 console attribute word (`char_attr_normal`).
    LegacyConsole,
    /// Virtual terminal processing foreground/background registers
    /// (`fg_normal`, `bg_normal`).
    VirtualTerminal,
}

impl W32ScreenColorScope {
    #[must_use]
    pub fn from_vtp_arg(vtp: Value) -> Self {
        if vtp.is_nil() {
            Self::LegacyConsole
        } else {
            Self::VirtualTerminal
        }
    }
}

/// Legacy Win32 console default attribute word (`char_attr_normal`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum W32LegacyCharAttr {
    /// Before `initialize_w32_display` or `set-screen-color`: GNU static zero.
    Uninitialized,
    /// Initialized from `CONSOLE_SCREEN_BUFFER_INFO.wAttributes` or updated
    /// via `(set-screen-color FG BG nil)`.
    Active(u16),
}

impl W32LegacyCharAttr {
    const fn raw(self) -> u16 {
        match self {
            Self::Uninitialized => 0,
            Self::Active(attr) => attr,
        }
    }

    const fn active(self) -> Option<u16> {
        match self {
            Self::Uninitialized => None,
            Self::Active(attr) => Some(attr),
        }
    }
}

/// Process-wide Windows console state backing `w32console` primitives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct W32ConsoleState {
    vt_mode: W32VirtualTerminalMode,
    legacy_attr: W32LegacyCharAttr,
    fg_normal: i64,
    bg_normal: i64,
}

impl Default for W32ConsoleState {
    fn default() -> Self {
        Self::new()
    }
}

impl W32ConsoleState {
    /// GNU default before `initialize_w32_display` runs:
    /// `w32_use_virtual_terminal = 1` (`src/w32console.c:81`),
    /// `char_attr_normal = 0`, `fg_normal = 0`, `bg_normal = 0`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            vt_mode: W32VirtualTerminalMode::Enabled,
            legacy_attr: W32LegacyCharAttr::Uninitialized,
            fg_normal: 0,
            bg_normal: 0,
        }
    }

    /// Seed console state from a live Win32 console buffer, matching GNU
    /// `initialize_w32_display` (`src/w32console.c:1082-1084`) and
    /// `w32con_setup_virtual_terminal` (`src/w32console.c:633-652`).
    pub fn configure_from_console(
        &mut self,
        vt_mode: W32VirtualTerminalMode,
        initial_attributes: u16,
    ) {
        self.vt_mode = vt_mode;
        self.legacy_attr = W32LegacyCharAttr::Active(initial_attributes);
        self.fg_normal = i64::from(initial_attributes & 0x000f);
        self.bg_normal = i64::from((initial_attributes >> 4) & 0x000f);
    }

    #[must_use]
    pub const fn virtual_terminal_mode(&self) -> W32VirtualTerminalMode {
        self.vt_mode
    }

    /// Return `(foreground, background)` color indices for `scope`, matching
    /// GNU `Fget_screen_color` (`src/w32console.c:1185-1188`).
    #[must_use]
    pub const fn screen_color(&self, scope: W32ScreenColorScope) -> (i64, i64) {
        match scope {
            W32ScreenColorScope::LegacyConsole => {
                let raw = self.legacy_attr.raw();
                ((raw & 0x000f) as i64, ((raw >> 4) & 0x000f) as i64)
            }
            W32ScreenColorScope::VirtualTerminal => (self.fg_normal, self.bg_normal),
        }
    }

    /// Update screen colors for `scope`, matching GNU `Fset_screen_color`
    /// (`src/w32console.c:1158-1166`).
    pub fn set_screen_color(
        &mut self,
        foreground: i64,
        background: i64,
        scope: W32ScreenColorScope,
    ) {
        match scope {
            W32ScreenColorScope::LegacyConsole => {
                let fg = foreground as u16;
                let bg = background as u16;
                self.legacy_attr = W32LegacyCharAttr::Active(fg.wrapping_add(bg.wrapping_shl(4)));
            }
            W32ScreenColorScope::VirtualTerminal => {
                self.fg_normal = foreground;
                self.bg_normal = background;
            }
        }
    }

    /// Active legacy Win32 console `WORD` attribute if initialized or set.
    #[must_use]
    pub const fn active_legacy_char_attr(&self) -> Option<u16> {
        self.legacy_attr.active()
    }
}

static W32_CONSOLE_STATE: Mutex<W32ConsoleState> = Mutex::new(W32ConsoleState::new());

fn with_w32_console_state<R>(f: impl FnOnce(&mut W32ConsoleState) -> R) -> R {
    let mut guard = W32_CONSOLE_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut guard)
}

/// Record the probed Windows console VT mode and initial `wAttributes` at
/// interactive `-nw` startup (`src/w32console.c:633-652`, `:1082-1084`).
pub fn configure_w32_console_state(vt_mode: W32VirtualTerminalMode, initial_attributes: u16) {
    with_w32_console_state(|state| state.configure_from_console(vt_mode, initial_attributes));
}

/// Active legacy console default attributes (`char_attr_normal`), if configured
/// by console startup or `(set-screen-color FG BG nil)`.
#[must_use]
pub fn w32_console_legacy_char_attr() -> Option<u16> {
    with_w32_console_state(|state| state.active_legacy_char_attr())
}

#[cfg(test)]
pub(crate) fn reset_w32_console_state_for_test() {
    with_w32_console_state(|state| *state = W32ConsoleState::new());
}

/// `(w32-use-virtual-terminal-p)` — GNU `src/w32console.c:1208-1213`.
#[doc(hidden)]
#[inline]
pub fn builtin_w32_use_virtual_terminal_p(_eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_w32_use_virtual_terminal_p_slice(_eval, &args)
}

#[doc(hidden)]
pub fn builtin_w32_use_virtual_terminal_p_slice(_eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("w32-use-virtual-terminal-p", &args, 0)?;
    let enabled = with_w32_console_state(|state| state.virtual_terminal_mode().is_enabled());
    Ok(Value::bool_val(enabled))
}

/// `(get-screen-color &optional VTP)` — GNU `src/w32console.c:1172-1189`.
#[doc(hidden)]
#[inline]
pub fn builtin_get_screen_color(_eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_get_screen_color_slice(_eval, &args)
}

#[doc(hidden)]
pub fn builtin_get_screen_color_slice(_eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_max_args("get-screen-color", &args, 1)?;
    let scope = W32ScreenColorScope::from_vtp_arg(args.first().copied().unwrap_or(Value::NIL));
    let (fg, bg) = with_w32_console_state(|state| state.screen_color(scope));
    Ok(Value::list(vec![Value::fixnum(fg), Value::fixnum(bg)]))
}

/// `(set-screen-color FOREGROUND BACKGROUND &optional VTP)` — GNU `src/w32console.c:1144-1170`.
#[doc(hidden)]
#[inline]
pub fn builtin_set_screen_color(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_set_screen_color_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_set_screen_color_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args_range("set-screen-color", &args, 2, 3)?;
    let fg = expect_wholenump(&args[0])?;
    let bg = expect_wholenump(&args[1])?;
    let scope = W32ScreenColorScope::from_vtp_arg(args.get(2).copied().unwrap_or(Value::NIL));
    with_w32_console_state(|state| state.set_screen_color(fg, bg, scope));
    crate::emacs_core::window_cmds::builtin_recenter(eval, vec![Value::NIL, Value::T])?;
    Ok(Value::T)
}

#[cfg(test)]
#[path = "w32console/tests/w32console_test.rs"]
mod tests;
