//! Lisp text that came out of the printer.
//!
//! `prin1`, `princ`, and `format-message` produce this type. It is not a log
//! string. There is no [`std::fmt::Display`], [`std::fmt::Debug`], or
//! [`std::ops::Deref`] to `str`, so `format!("{}", printed)`,
//! `format!("{:?}", printed)`, `printed.to_string()`, `eprintln!("{printed}")`,
//! and `tracing` `%` / `?` fields all fail to compile, whatever the function
//! that produced the value is called.
//!
//! The public sinks carry the printed text to its final owner:
//!
//! - [`LispPrinted::into_lisp_string`] for a Lisp string/`prin1-to-string`
//!   caller, a signal's data, or a buffer.
//! - [`LispPrinted::write_stderr`] / [`LispPrinted::write_file`] for a host
//!   file or the process stderr. Those sinks take the destination; they do
//!   not hand back a `Vec<u8>` or an `impl Write` a caller can decode.
//! - [`LispPrinted::into_protocol_string`] for an audited protocol field that
//!   cannot hold this type (`ImageDiagnosticSubject`). The diagnostic guard
//!   rejects that name outside an audited function.
//!
//! The unbounded text extractors [`LispPrinted::as_lisp_text`] and
//! [`LispPrinted::into_lisp_text`] are `pub(crate)`: only the printer modules
//! and the final sinks inside this crate can turn printer output into a Rust
//! `String`. A hoisted `let t = print_value(v).into_lisp_text()` therefore
//! cannot be written outside the crate at all; the diagnostic guard remains a
//! backstop for the in-crate sink code.

use neovm_value::value::Value;

/// Owned Lisp printer text. See the module comment for the sink rules.
#[must_use]
#[derive(Clone, PartialEq, Eq)]
pub struct LispPrinted(String);

impl LispPrinted {
    pub(crate) fn from_printer(text: String) -> Self {
        Self(text)
    }

    /// Borrow the unbounded Lisp-printed text.
    ///
    /// Production visibility is crate-private: this is the printer/sink-only
    /// path. Lisp-visible callers use [`Self::into_lisp_string`]; host callers
    /// use [`Self::write_stderr`] or [`Self::write_file`].
    ///
    /// `test-support` builds (the oracle, core and example test harnesses)
    /// keep the extractor public so a test can compare printed text without a
    /// second printer. Production builds never enable that feature.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn as_lisp_text(&self) -> &str {
        &self.0
    }

    /// Consume the unbounded Lisp-printed text as a Rust `String`.
    ///
    /// Production visibility is crate-private (see [`Self::as_lisp_text`]).
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn into_lisp_text(self) -> String {
        self.0
    }

    #[must_use]
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) fn as_lisp_text(&self) -> &str {
        &self.0
    }

    #[must_use]
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) fn into_lisp_text(self) -> String {
        self.0
    }

    /// The Lisp string a `prin1-to-string` or `interactive` caller receives.
    #[must_use]
    pub fn into_lisp_string(self) -> Value {
        Value::string(self.0)
    }

    /// Printer text for a protocol field that cannot hold [`LispPrinted`].
    ///
    /// This is not a byte buffer. A `Vec<u8>` or `impl Write` sink can be
    /// decoded with `from_utf8_lossy` and logged; this method is the one
    /// named door, and the diagnostic guard rejects the name outside an
    /// audited function.
    #[must_use]
    pub fn into_protocol_string(self) -> String {
        self.0
    }

    /// Write the printer's exact bytes to the process stderr.
    pub fn write_stderr(&self) -> std::io::Result<()> {
        use std::io::Write;
        std::io::stderr().write_all(self.0.as_bytes())
    }

    /// Write the printer's exact bytes to an already-open file.
    pub fn write_file(&self, file: &mut std::fs::File) -> std::io::Result<()> {
        use std::io::Write;
        file.write_all(self.0.as_bytes())
    }
}

impl PartialEq<str> for LispPrinted {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for LispPrinted {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<String> for LispPrinted {
    fn eq(&self, other: &String) -> bool {
        &self.0 == other
    }
}

impl PartialEq<LispPrinted> for str {
    fn eq(&self, other: &LispPrinted) -> bool {
        self == other.0
    }
}

impl PartialEq<LispPrinted> for &str {
    fn eq(&self, other: &LispPrinted) -> bool {
        *self == other.0
    }
}

impl PartialEq<LispPrinted> for String {
    fn eq(&self, other: &LispPrinted) -> bool {
        self == &other.0
    }
}
