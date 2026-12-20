//! Coding fields are decoded at their native percent stop, never at entry.
//!
//! GNU xdisp.c `decode_mode_spec` (29368, 29779-29812) reads the current
//! buffer and original window frame when it encounters %z/%Z. The registry
//! borrow below exists only for that native span; it cannot cross :eval/%M.

use super::{ModeLineNativeFieldWidth, ModeLineRendered, Value, VariableView};
use neovm_text::emacs_core::coding::CodingSystemManager;
use neovm_value::emacs_char::{EmacsChar, MAX_MULTIBYTE_LENGTH};
use neovm_value::heap_types::LispString;
use neovm_value::intern::WellKnown;

/// Immutable original-frame class; selecting another frame in :eval cannot
/// change whether this formatter's frame has a terminal-coding prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CodingFrame {
    WindowSystem,
    Tty,
}

impl From<&crate::window::Frame> for CodingFrame {
    fn from(frame: &crate::window::Frame) -> Self {
        if frame.effective_window_system().is_none() {
            Self::Tty
        } else {
            Self::WindowSystem
        }
    }
}

/// A native decoder borrows the authoritative registry anew after each Lisp
/// callback. The split-state test seam has no Context/registry authority.
#[derive(Clone, Copy)]
pub(super) enum CodingAccess<'native> {
    Registry(&'native CodingSystemManager),
    #[cfg(any(test, feature = "test-support"))]
    SplitState,
}

#[derive(Clone, Copy)]
pub(super) enum CodingDetail {
    Mnemonic,
    WithEndOfLine,
}

static_assertions::assert_eq_size!(CodingAccess<'static>, usize);
static_assertions::assert_eq_size!(CodingFrame, u8);

impl CodingAccess<'_> {
    fn frame_mnemonics(self, frame: CodingFrame, _vars: VariableView<'_>) -> FrameCodingMnemonics {
        match frame {
            CodingFrame::WindowSystem => FrameCodingMnemonics::WindowSystem,
            CodingFrame::Tty => {
                let (keyboard, terminal) = match self {
                    Self::Registry(manager) => (
                        coding_system_mnemonic_char(self, manager.keyboard_coding_sym()),
                        coding_system_mnemonic_char(self, manager.terminal_coding_sym()),
                    ),
                    #[cfg(any(test, feature = "test-support"))]
                    Self::SplitState => {
                        let keyboard = _vars
                            .value_by_name_without_buffer(
                                neovm_value::symbol::BufferlessAccess::Test,
                                "keyboard-coding-system",
                            )
                            .and_then(|value| value.as_bare_symbol_id());
                        let terminal = _vars
                            .value_by_name_without_buffer(
                                neovm_value::symbol::BufferlessAccess::Test,
                                "terminal-coding-system",
                            )
                            .and_then(|value| value.as_bare_symbol_id());
                        (
                            keyboard
                                .map(|name| coding_system_mnemonic_char(self, name))
                                .unwrap_or(EmacsChar::from_char('-')),
                            terminal
                                .map(|name| coding_system_mnemonic_char(self, name))
                                .unwrap_or(EmacsChar::from_char('-')),
                        )
                    }
                };
                FrameCodingMnemonics::Tty { keyboard, terminal }
            }
        }
    }

    /// The sole coding-field renderer. Nothing in this borrow span can call
    /// Lisp. Any emitted EOL string/properties join the existing accumulator
    /// roots before the walker can enter a later callback; none is retained
    /// by the formatter context or by this access token.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn append_field(
        self,
        detail: CodingDetail,
        frame: CodingFrame,
        vars: VariableView<'_>,
        buffers: &neovm_edit::buffer::BufferManager,
        result: &mut ModeLineRendered,
        properties: &[(Value, Value)],
        width: ModeLineNativeFieldWidth,
    ) {
        let buffer = buffers.current_buffer();
        let coding_name = buffer
            .and_then(|buffer| buffer.buffer_local_value("buffer-file-coding-system"))
            .and_then(|value| value.as_bare_symbol_id());
        let mnemonic = coding_name
            .map(|name| coding_system_mnemonic_char(self, name))
            .unwrap_or(EmacsChar::from_char('-'));
        let buffer_coding = if buffer.is_some_and(|buffer| !buffer.get_multibyte()) {
            BufferCodingDisplay::UnibyteBlank
        } else {
            BufferCodingDisplay::Multibyte { mnemonic }
        };
        let mut bytes = buffer_coding.with_frame(self.frame_mnemonics(frame, vars));
        if matches!(detail, CodingDetail::WithEndOfLine) {
            let eol = coding_name.and_then(|name| {
                coding_system_eol_indicator_value(vars, buffers.current_buffer(), name)
            });
            match eol {
                Some(indicator) => {
                    // GNU copies source bytes without donating string properties
                    // (xdisp.c:29325-29346). Keep the existing accepted EOL domain.
                    if let Some(string) = indicator.as_lisp_string() {
                        bytes.extend_from_slice(string.as_bytes());
                    } else if let Some(character) = indicator.as_char() {
                        append_mnemonic_bytes(&mut bytes, EmacsChar::from_char(character));
                    }
                }
                None => bytes.push(b':'),
            }
        }
        let segment = coding_field_segment(bytes);
        super::append_mode_line_percent_segment(result, segment, properties, i64::from(width));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameCodingMnemonics {
    WindowSystem,
    Tty {
        keyboard: EmacsChar,
        terminal: EmacsChar,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferCodingDisplay {
    Multibyte { mnemonic: EmacsChar },
    UnibyteBlank,
}

impl BufferCodingDisplay {
    /// GNU `decode_mode_spec` emits keyboard, terminal, then buffer coding on a
    /// non-window-system frame.  It calls the same helper for all three, and
    /// that helper blanks every mnemonic when the current buffer is unibyte
    /// (`src/xdisp.c:29238-29276`).
    fn with_frame(self, frame: FrameCodingMnemonics) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(3 * MAX_MULTIBYTE_LENGTH);
        match (self, frame) {
            (Self::Multibyte { mnemonic }, FrameCodingMnemonics::WindowSystem) => {
                append_mnemonic_bytes(&mut bytes, mnemonic);
            }
            (Self::Multibyte { mnemonic }, FrameCodingMnemonics::Tty { keyboard, terminal }) => {
                append_mnemonic_bytes(&mut bytes, keyboard);
                append_mnemonic_bytes(&mut bytes, terminal);
                append_mnemonic_bytes(&mut bytes, mnemonic);
            }
            (Self::UnibyteBlank, FrameCodingMnemonics::WindowSystem) => bytes.push(b' '),
            (Self::UnibyteBlank, FrameCodingMnemonics::Tty { .. }) => {
                bytes.extend_from_slice(b"   ")
            }
        }
        bytes
    }
}

fn append_mnemonic_bytes(bytes: &mut Vec<u8>, mnemonic: EmacsChar) {
    let mut encoded = [0; MAX_MULTIBYTE_LENGTH];
    let len = mnemonic.char_string(&mut encoded);
    bytes.extend_from_slice(&encoded[..len]);
}

/// decode_mode_spec produces one C string. GNU then uses strlen and
/// build_string, so NUL truncation and automatic byte classification apply
/// to the complete field, including the terminal prefixes and EOL bytes.
fn coding_field_segment(mut bytes: Vec<u8>) -> ModeLineRendered {
    if let Some(nul) = bytes.iter().position(|&byte| byte == 0) {
        bytes.truncate(nul);
    }
    let string = LispString::from_auto_emacs_bytes(bytes);
    let mut segment = ModeLineRendered::default();
    segment.append_lisp_string_text(&string);
    segment
}

/// Derive coding system mnemonic character from coding system name.
///
/// Matches GNU `decode_mode_spec_coding` heuristics for common systems.
fn coding_system_mnemonic_char(
    access: CodingAccess<'_>,
    cs_name: neovm_value::intern::SymId,
) -> EmacsChar {
    let registered = match access {
        CodingAccess::Registry(manager) => manager.mode_line_mnemonic(cs_name),
        #[cfg(any(test, feature = "test-support"))]
        CodingAccess::SplitState => None,
    };
    if let Some(mnemonic) = registered {
        return mnemonic;
    }
    let cs_name = neovm_value::intern::resolve_sym(cs_name);
    let base = cs_name
        .strip_suffix("-unix")
        .or_else(|| cs_name.strip_suffix("-dos"))
        .or_else(|| cs_name.strip_suffix("-mac"))
        .unwrap_or(cs_name);
    EmacsChar::from_char(match base {
        "utf-8"
        | "utf-8-emacs"
        | "utf-8-auto"
        | "mule-utf-8"
        | "utf-16"
        | "utf-16-be"
        | "utf-16-le"
        | "utf-16be"
        | "utf-16le"
        | "utf-16be-with-signature"
        | "utf-16le-with-signature" => 'U',
        "undecided" | "prefer-utf-8" | "nil" => '-',
        "raw-text" => '=',
        "no-conversion" | "binary" => '=',
        "us-ascii" | "ascii" => '.',
        "iso-8859-1" | "iso-latin-1" | "latin-1" => '1',
        "iso-8859-2" | "iso-latin-2" | "latin-2" => '2',
        "iso-8859-3" | "latin-3" => '3',
        "iso-8859-4" | "latin-4" => '4',
        "iso-8859-5" | "latin-5" => '5',
        "iso-2022-jp" | "junet" => 'J',
        "euc-jp" => 'E',
        "shift_jis" | "sjis" => 'S',
        "iso-2022-kr" => 'K',
        "euc-kr" => 'e',
        "gb2312" | "euc-cn" | "cn-gb" => 'C',
        "big5" => 'B',
        _ => '-',
    })
}

/// Derive EOL type indicator from coding system name, using the
/// `eol-mnemonic-*` variables in `buf` (matches GNU semantics).
fn coding_system_eol_indicator_value(
    vars: VariableView<'_>,
    buf: Option<&neovm_edit::buffer::Buffer>,
    cs_name: neovm_value::intern::SymId,
) -> Option<Value> {
    let cs_name = neovm_value::intern::resolve_sym(cs_name);
    let variable = if cs_name.ends_with("-dos") {
        WellKnown::EolMnemonicDos
    } else if cs_name.ends_with("-mac") {
        WellKnown::EolMnemonicMac
    } else if cs_name.ends_with("-unix") {
        WellKnown::EolMnemonicUnix
    } else {
        WellKnown::EolMnemonicUndecided
    };
    vars.value_in_buffer(buf, variable.id())
        .filter(|value| value.is_string() || value.as_char().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn character(code: u32) -> EmacsChar {
        EmacsChar::from_code(code).expect("valid test character")
    }

    // The accumulator stores unibyte high bytes as byte8 codes so later
    // multibyte promotion is lossless. Assert the emitted Lisp-string codes.
    fn emitted_codes(segment: &ModeLineRendered) -> Vec<u32> {
        let string =
            super::super::mode_line_lisp_string_from_codes(&segment.text, segment.multibyte);
        if string.is_multibyte() {
            segment.text.clone()
        } else {
            string
                .as_bytes()
                .iter()
                .map(|&byte| u32::from(byte))
                .collect()
        }
    }

    #[test]
    fn coding_field_applies_c_string_character_domain() {
        crate::test_utils::init_test_tracing();
        for (code, expected, multibyte) in [
            (0, vec![], false),
            (0xd800, vec![0xd800], true),
            (0x110000, vec![0x110000], true),
            (0x3fff80, vec![192, 128], false),
            (0x3fffff, vec![193, 191], false),
        ] {
            let bytes = BufferCodingDisplay::Multibyte {
                mnemonic: character(code),
            }
            .with_frame(FrameCodingMnemonics::WindowSystem);
            let segment = coding_field_segment(bytes);
            assert_eq!(emitted_codes(&segment), expected, "mnemonic {code:#x}");
            assert_eq!(segment.multibyte, multibyte, "mnemonic {code:#x}");
        }
    }

    #[test]
    fn coding_field_classifies_terminal_and_eol_bytes_together() {
        crate::test_utils::init_test_tracing();
        let mut bytes = BufferCodingDisplay::Multibyte {
            mnemonic: character(0xd800),
        }
        .with_frame(FrameCodingMnemonics::Tty {
            keyboard: character(0xe9),
            terminal: character(0x3fff80),
        });
        bytes.extend_from_slice(b":");
        let expected: Vec<u32> = bytes.iter().map(|&byte| u32::from(byte)).collect();
        let segment = coding_field_segment(bytes);
        assert_eq!(emitted_codes(&segment), expected);
        assert!(!segment.multibyte);

        let mut bytes = BufferCodingDisplay::Multibyte {
            mnemonic: character(0xe9),
        }
        .with_frame(FrameCodingMnemonics::WindowSystem);
        // An accepted unibyte EOL string can make the entire field unibyte.
        bytes.push(0xff);
        let segment = coding_field_segment(bytes);
        assert_eq!(emitted_codes(&segment), vec![0xc3, 0xa9, 0xff]);
        assert!(!segment.multibyte);
    }

    #[test]
    fn coding_field_truncates_at_first_nul_after_assembling_all_bytes() {
        crate::test_utils::init_test_tracing();
        let mut bytes = BufferCodingDisplay::Multibyte {
            mnemonic: character(0xe9),
        }
        .with_frame(FrameCodingMnemonics::Tty {
            keyboard: character(b'K'.into()),
            terminal: character(0),
        });
        bytes.extend_from_slice(b":tail");
        let segment = coding_field_segment(bytes);
        assert_eq!(emitted_codes(&segment), vec![u32::from(b'K')]);
        assert!(!segment.multibyte);

        let mut bytes = BufferCodingDisplay::Multibyte {
            mnemonic: character(b'U'.into()),
        }
        .with_frame(FrameCodingMnemonics::WindowSystem);
        bytes.extend_from_slice(b":\0tail");
        assert_eq!(
            emitted_codes(&coding_field_segment(bytes)),
            vec![u32::from(b'U'), u32::from(b':')]
        );
    }

    #[test]
    fn unibyte_buffer_blanks_every_terminal_mnemonic() {
        crate::test_utils::init_test_tracing();
        let frame = FrameCodingMnemonics::Tty {
            keyboard: character(0),
            terminal: character(0x3fff80),
        };
        assert_eq!(BufferCodingDisplay::UnibyteBlank.with_frame(frame), b"   ");
        assert_eq!(
            BufferCodingDisplay::UnibyteBlank.with_frame(FrameCodingMnemonics::WindowSystem),
            b" "
        );
    }
}
