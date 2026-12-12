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
//! - [`LispPrinted::into_lisp_bytes`] / [`LispPrinted::write_to`] for host
//!   interchange (batch runners, stderr). A byte sink cannot be a log field.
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
    /// use [`Self::into_lisp_bytes`] or [`Self::write_to`].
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

    /// The printer's exact text as bytes, for host interchange.
    ///
    /// A byte sink is not a log field: `Vec<u8>` has no `Display`/`Debug`
    /// formatting contract for Lisp text, and this consumes the value.
    #[must_use]
    pub fn into_lisp_bytes(self) -> Vec<u8> {
        self.0.into_bytes()
    }

    /// Write the printer's exact text to a host sink (stderr, a file).
    ///
    /// The sink writes bytes; it cannot become a tracing format argument.
    pub fn write_to(&self, sink: &mut impl std::io::Write) -> std::io::Result<()> {
        sink.write_all(self.0.as_bytes())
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
