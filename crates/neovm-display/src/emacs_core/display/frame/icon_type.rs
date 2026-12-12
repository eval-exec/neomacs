//! GNU `icon-type` decision, split from the native window update.
//!
//! `gui_set_frame_parameters_1` (`src/frame.c`) stores the parameter and then
//! calls the backend setter. The setter's no-op skips only the window-manager
//! update. An `error` does not roll the store back.
//!
//! Source, pinned GNU Emacs 31.1 `a360712c9d`:
//! - X11 `x_set_icon_type` (`src/xfns.c`) and `x_bitmap_icon` (`src/xterm.c`).
//! - Windows `w32_set_icon_type` (`src/w32fns.c`) and `w32_bitmap_icon`
//!   (`src/w32term.c`). Windows Lisp is UNATTESTED.
//! - NS `ns_set_icon_type` (`src/nsfns.m`). macOS Lisp is UNATTESTED.
//!   `ns-icon-type-alist` is not walked: `nil` installs the application icon.
//! - A terminal frame has no `FRAME_RIF` handler, so the value is only stored.

use neovm_value::value::Value;

use crate::window::{Frame, FrameParam};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IconBackend {
    Tty,
    X11,
    Windows,
    Ns,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WindowsStandardIcon {
    Application = 0,
    Hand = 1,
    Question = 2,
    Exclamation = 3,
    Asterisk = 4,
    Winlogo = 5,
}

impl WindowsStandardIcon {
    pub(crate) const fn code(self) -> u8 {
        self as u8
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum IconHostUpdate {
    Keep,
    Default,
    Clear,
    File { path: String },
    WindowsStandard(WindowsStandardIcon),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum IconApply {
    Done(IconHostUpdate),
    /// Backend hook returned failure. Lisp signals after the store.
    NoIconWindow,
    /// NS `CHECK_STRING` after a non-string, non-symbol value was stored.
    NotAString,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct IconDecision {
    pub(crate) stored: Value,
    pub(crate) apply: IconApply,
}

/// GNU's `gui_default_parameter` value: `t` on X11 and PGTK, `nil` on
/// Windows and NS. The attested oracle is linux-gtk3, so this build's GUI
/// frames use `t`.
pub(crate) fn gui_default_icon_value() -> Value {
    if cfg!(any(target_os = "windows", target_os = "macos")) {
        Value::NIL
    } else {
        Value::T
    }
}

pub(crate) fn backend_for_frame(frame: &Frame) -> IconBackend {
    if frame.effective_window_system().is_none() {
        IconBackend::Tty
    } else if cfg!(target_os = "windows") {
        IconBackend::Windows
    } else if cfg!(target_os = "macos") {
        IconBackend::Ns
    } else {
        IconBackend::X11
    }
}

/// Stored `icon-type`, or the platform default on a GUI frame that has not
/// been seeded yet. A terminal frame with no store reads `nil`.
pub(crate) fn effective_icon_type(frame: &Frame) -> Value {
    if let Some(stored) = frame.known_parameter(FrameParam::IconType) {
        return stored;
    }
    if frame.effective_window_system().is_some() {
        gui_default_icon_value()
    } else {
        Value::NIL
    }
}

pub(crate) fn decide(backend: IconBackend, old: Value, new: Value) -> IconDecision {
    match backend {
        IconBackend::Tty => IconDecision {
            stored: new,
            apply: IconApply::Done(IconHostUpdate::Keep),
        },
        IconBackend::X11 => decide_x11(old, new),
        IconBackend::Windows => decide_windows(old, new),
        IconBackend::Ns => decide_ns(new),
    }
}

fn decide_x11(old: Value, new: Value) -> IconDecision {
    let same_string = strings_equal(old, new);
    let same_non_string_class =
        !old.is_string() && !new.is_string() && old.is_nil() == new.is_nil();
    let update = if same_string || same_non_string_class {
        IconHostUpdate::Keep
    } else if new.is_nil() {
        IconHostUpdate::Clear
    } else if new.is_string() {
        IconHostUpdate::File {
            path: icon_path(new),
        }
    } else {
        IconHostUpdate::Default
    };
    IconDecision {
        stored: new,
        apply: IconApply::Done(update),
    }
}

fn decide_windows(old: Value, new: Value) -> IconDecision {
    let noop = (old.is_nil() && new.is_nil()) || strings_equal(old, new) || symbols_eq(old, new);
    if noop {
        return IconDecision {
            stored: new,
            apply: IconApply::Done(IconHostUpdate::Keep),
        };
    }
    let apply = if new.is_nil() {
        IconApply::Done(IconHostUpdate::Default)
    } else if new.is_string() {
        IconApply::Done(IconHostUpdate::File {
            path: icon_path(new),
        })
    } else if let Some(standard) = windows_standard(new) {
        IconApply::Done(IconHostUpdate::WindowsStandard(standard))
    } else {
        IconApply::NoIconWindow
    };
    IconDecision { stored: new, apply }
}

fn decide_ns(new: Value) -> IconDecision {
    if new.is_nil() {
        return IconDecision {
            stored: new,
            apply: IconApply::Done(IconHostUpdate::Default),
        };
    }
    if let Some(name) = symbol_name(new) {
        return IconDecision {
            stored: Value::string(name),
            apply: IconApply::Done(IconHostUpdate::File {
                path: name.to_owned(),
            }),
        };
    }
    if new.is_string() {
        return IconDecision {
            stored: new,
            apply: IconApply::Done(IconHostUpdate::File {
                path: icon_path(new),
            }),
        };
    }
    IconDecision {
        stored: new,
        apply: IconApply::NotAString,
    }
}

fn windows_standard(value: Value) -> Option<WindowsStandardIcon> {
    match symbol_name(value)? {
        "application" => Some(WindowsStandardIcon::Application),
        "hand" => Some(WindowsStandardIcon::Hand),
        "question" => Some(WindowsStandardIcon::Question),
        "exclamation" => Some(WindowsStandardIcon::Exclamation),
        "asterisk" => Some(WindowsStandardIcon::Asterisk),
        "winlogo" => Some(WindowsStandardIcon::Winlogo),
        _ => None,
    }
}

fn symbol_name(value: Value) -> Option<&'static str> {
    if value.is_nil() {
        None
    } else {
        value.as_bare_symbol_name()
    }
}

fn symbols_eq(old: Value, new: Value) -> bool {
    match (symbol_name(old), symbol_name(new)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn strings_equal(old: Value, new: Value) -> bool {
    match (old.as_lisp_string(), new.as_lisp_string()) {
        (Some(left), Some(right)) => left.as_bytes() == right.as_bytes(),
        _ => false,
    }
}

fn icon_path(value: Value) -> String {
    value
        .as_lisp_string()
        .map(|text| String::from_utf8_lossy(text.as_bytes()).into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> IconApply {
        IconApply::Done(IconHostUpdate::File {
            path: path.to_owned(),
        })
    }

    fn arm() {
        crate::test_utils::init_test_tracing();
    }

    #[test]
    fn x11_matches_the_attested_linux_gtk3_rows() {
        arm();
        let t = Value::T;
        let path = Value::string("/icons/app.png");
        let again = Value::string("/icons/app.png");
        let bad = Value::string("/no/such/icon.xpm");
        let question = Value::symbol("question");
        let integer = Value::fixnum(1);

        let first = decide(IconBackend::X11, t, path);
        assert_eq!(first.stored, path);
        assert_eq!(first.apply, file("/icons/app.png"));

        let repeat = decide(IconBackend::X11, path, again);
        assert_eq!(repeat.apply, IconApply::Done(IconHostUpdate::Keep));

        let missing = decide(IconBackend::X11, path, bad);
        assert_eq!(missing.stored, bad);
        assert_eq!(missing.apply, file("/no/such/icon.xpm"));

        let cleared = decide(IconBackend::X11, bad, Value::NIL);
        assert_eq!(cleared.apply, IconApply::Done(IconHostUpdate::Clear));

        let restored = decide(IconBackend::X11, Value::NIL, t);
        assert_eq!(restored.apply, IconApply::Done(IconHostUpdate::Default));

        let same_class = decide(IconBackend::X11, t, question);
        assert_eq!(same_class.stored, question);
        assert_eq!(same_class.apply, IconApply::Done(IconHostUpdate::Keep));

        let number = decide(IconBackend::X11, question, integer);
        assert_eq!(number.stored, integer);
        assert_eq!(number.apply, IconApply::Done(IconHostUpdate::Keep));

        let empty = decide(IconBackend::X11, t, Value::string(""));
        assert_eq!(empty.apply, file(""));
    }

    #[test]
    fn windows_rules_are_the_w32_source_contract() {
        arm();
        let nil = Value::NIL;
        let kept = decide(IconBackend::Windows, nil, nil);
        assert_eq!(kept.apply, IconApply::Done(IconHostUpdate::Keep));

        let question = decide(IconBackend::Windows, nil, Value::symbol("question"));
        assert_eq!(
            question.apply,
            IconApply::Done(IconHostUpdate::WindowsStandard(
                WindowsStandardIcon::Question
            ))
        );
        assert_eq!(
            WindowsStandardIcon::Question.code(),
            2,
            "w32_bitmap_icon symbol order"
        );

        let again = decide(
            IconBackend::Windows,
            Value::symbol("question"),
            Value::symbol("question"),
        );
        assert_eq!(again.apply, IconApply::Done(IconHostUpdate::Keep));

        for value in [Value::T, Value::symbol("bogus"), Value::fixnum(1)] {
            let rejected = decide(IconBackend::Windows, nil, value);
            assert_eq!(rejected.stored, value);
            assert_eq!(rejected.apply, IconApply::NoIconWindow);
        }

        let path = decide(IconBackend::Windows, nil, Value::string("app.ico"));
        assert_eq!(path.apply, file("app.ico"));
    }

    #[test]
    fn ns_rewrites_a_symbol_and_rejects_a_non_string() {
        arm();
        let symbol = decide(IconBackend::Ns, Value::NIL, Value::T);
        assert_eq!(symbol.stored, Value::string("t"));
        assert_eq!(symbol.apply, file("t"));

        let cleared = decide(IconBackend::Ns, Value::string("t"), Value::NIL);
        assert_eq!(cleared.apply, IconApply::Done(IconHostUpdate::Default));

        let integer = Value::fixnum(1);
        let rejected = decide(IconBackend::Ns, Value::NIL, integer);
        assert_eq!(rejected.stored, integer);
        assert_eq!(rejected.apply, IconApply::NotAString);
    }

    #[test]
    fn a_terminal_only_stores() {
        arm();
        let path = Value::string("/icons/app.png");
        let decision = decide(IconBackend::Tty, Value::NIL, path);
        assert_eq!(decision.stored, path);
        assert_eq!(decision.apply, IconApply::Done(IconHostUpdate::Keep));
    }
}
