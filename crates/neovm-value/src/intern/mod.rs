//! Process-global symbol registry backed by a separate string atom table.
//!
//! `SymId` is Lisp symbol identity and must stay stable across evaluator
//! creation/destruction so values can be formatted, compared, and moved
//! between contexts without keeping an old `Context` alive just for name
//! resolution. The runtime therefore uses a single append-only process symbol
//! registry.
//!
//! Name atoms are tracked separately via [`NameId`]. This mirrors GNU's model
//! more closely: a symbol is an object with a name, not just "slot N in the
//! string interner".

/// GNU's compiled `defsym_name[]` spellings, rendered by `cargo xtask
/// gnu-defsyms` from `gnu_defsyms.snapshot.tsv`.
#[path = "gnu_defsyms.generated.rs"]
pub(crate) mod gnu_defsyms_generated;

/// Whether `name` is a GNU `DEFSYM` spelling that this build interns at boot.
///
/// `make-docfile` gives GNU's initial obarray every spelling the build
/// compiles, and `Funintern` never removes one during dump construction. The
/// dump's transient-source normalizer asks this before it drops a symbol that
/// a since-unloaded Lisp file happened to read, so a DEFSYM-only symbol such
/// as `call` or `strings` survives into the dumped image.
#[doc(hidden)]
pub fn is_active_gnu_defsym_spelling(name: &str) -> bool {
    let table = gnu_defsyms_generated::GNU_DEFSYMS_BY_SPELLING;
    table
        .binary_search_by(|(spelling, _)| (*spelling).cmp(name))
        .map(|index| table[index].1.is_active())
        .unwrap_or(false)
}

/// Whether `name` is a literal `intern_c_string`/`intern` spelling that this
/// build's GNU sources intern at startup.
///
/// GNU's `syms_of_*` code interns these directly (`Fprovide`, cursor and DND
/// tables, feature names, ...), so no `DEFSYM` row covers them and the
/// `defsym_name[]` boot table cannot see them. The generator scans the
/// literals inside each compiled file's `syms_of_*` bodies
/// (`crates/neovm-value/src/intern/gnu_c_interns.snapshot.tsv`).
#[doc(hidden)]
pub fn is_active_gnu_c_intern_spelling(name: &str) -> bool {
    let table = gnu_defsyms_generated::GNU_C_INTERNS_BY_SPELLING;
    table
        .binary_search_by(|(spelling, _)| (*spelling).cmp(name))
        .map(|index| table[index].1.is_active())
        .unwrap_or(false)
}

/// Whether `name` is a literal `DEFUN ("...", ...)` subr name of a compiled
/// GNU object, which `defsubr` interns at startup.
///
/// GNU's image carries the names of every subr its objects declare. This port
/// declines a few of them (the X toolkit dialogs, D-Bus, other window-system
/// surfaces); their names stay members without a function. The generator
/// scans the literal DEFUN names of each compiled object behind that
/// profile's in-file `#if` guards (`gnu_c_defuns.snapshot.tsv`).
#[doc(hidden)]
pub fn is_active_gnu_c_defun_spelling(name: &str) -> bool {
    let table = gnu_defsyms_generated::GNU_C_DEFUNS_BY_SPELLING;
    table
        .binary_search_by(|(spelling, _)| (*spelling).cmp(name))
        .map(|index| table[index].1.is_active())
        .unwrap_or(false)
}

/// Whether `name` is a GNU `DEFSYM` spelling that this build's profile does
/// not compile in.
///
/// The fixed-id `WellKnown` table exists for internal identity, not for
/// obarray membership: a spelling whose defining sources belong to another
/// profile (`fontsize` is `nss`-only, `xwidgetp` needs `--with-xwidgets`)
/// must keep its id but stay out of this build's obarray, exactly as GNU's
/// compiled `defsym_name[]` does not contain it.
#[doc(hidden)]
pub fn is_gnu_defsym_spelling_absent_for_this_profile(name: &str) -> bool {
    let table = gnu_defsyms_generated::GNU_DEFSYMS_BY_SPELLING;
    table
        .binary_search_by(|(spelling, _)| (*spelling).cmp(name))
        .map(|index| !table[index].1.is_active())
        .unwrap_or(false)
}

// Host bits for the boot-extra allowlist (same vocabulary as the generated
// `DefsymGate`: Linux 1, macOS 2, Windows 4).
#[cfg(feature = "test-support")]
const BOOT_EXTRA_LINUX: u8 = 1;
#[cfg(feature = "test-support")]
const BOOT_EXTRA_MACOS: u8 = 2;
#[cfg(feature = "test-support")]
const BOOT_EXTRA_WINDOWS: u8 = 4;

/// One startup-intern path for a spelling this build does not `DEFSYM`.
///
/// The citation is data, not prose, so `boot_extra_citations_drift_from_the_pinned_source`
/// can re-read the pinned GNU checkout and fail when a cited line moves or no
/// longer proves the spelling. Literal citations contain the full spelling;
/// derived citations name the exact base declaration and its generation rule.
/// `source_line` is 1-based and counts LF-delimited source lines.
#[cfg(feature = "test-support")]
#[derive(Clone, Copy, Debug)]
struct GnuBootExtraDefsym {
    /// The obarray spelling.
    spelling: &'static str,
    origin: GnuBootSpellingOrigin,
    /// Applicable host profiles (`BOOT_EXTRA_*` bits); observations are below.
    host_mask: u8,
    /// GNU source file, relative to the checkout root.
    source_file: &'static str,
    /// 1-based line in that file.
    source_line: u32,
    /// Text that must still appear on that line of the pinned source.
    source_needle: &'static str,
}

/// How the cited startup path creates this exact spelling.
#[cfg(feature = "test-support")]
#[derive(Clone, Copy, Debug)]
enum GnuBootSpellingOrigin {
    Literal,
    CodingSubsidiary { base: &'static str },
}

#[cfg(feature = "test-support")]
impl GnuBootExtraDefsym {
    fn has_valid_citation_shape(&self) -> bool {
        if self.source_line == 0 || self.source_file.is_empty() {
            return false;
        }
        match self.origin {
            GnuBootSpellingOrigin::Literal => self.source_needle.contains(self.spelling),
            GnuBootSpellingOrigin::CodingSubsidiary { base } => {
                !base.is_empty()
                    && self.source_file.starts_with("lisp/")
                    && self.source_file.ends_with(".el")
                    && self.source_needle.strip_prefix("(define-coding-system '") == Some(base)
                    && matches!(
                        self.spelling.strip_prefix(base),
                        Some("-unix" | "-dos" | "-mac")
                    )
            }
        }
    }
}

/// Spellings that are boot obarray members although this profile does not
/// compile their `DEFSYM`, because preloaded Lisp or C startup interns them
/// while reading/initializing. This is an explicit, cited exception list, not
/// a general "gate absent => member" allowance: a member that is not listed
/// here still fails the profile-set test.
///
/// The original eighteen rows name startup paths observed on both profiles
/// (linux-gtk3 and macos-ns):
///
/// * `wheel-*`: lisp/loadup.el:263 unconditionally loads `mouse`, whose
///   `mouse-wheel-buttons` defcustom (lisp/mouse.el:137-138) is a quoted
///   alist; the reader interns the four wheel symbols on every platform.
/// * `condensed`/`expanded`/`reverse-italic`/`reverse-oblique`: `syms_of_font`
///   builds the three style tables, and `build_style_table`
///   (src/font.c:5717) calls `intern_c_string` on every name string in the
///   tables at src/font.c:69-107.
/// * `frame-title-format`/`icon-title-format`/`tool-bar-style`: `DEFVAR_LISP`
///   in `syms_of_xdisp` (src/xdisp.c:38656/38664/38817) interns each name.
/// * `lcms2`: `syms_of_lcms2` announces the feature with
///   `Fprovide (intern_c_string ("lcms2"), ...)` (src/lcms.c:601).
/// * `link`, `unknown`, `warning`, `underline`, `latin-1`,
///   `overriding-text-conversion-style`: preloaded Lisp reads the bare or
///   quoted symbol (`dnd.el`, `format.el`, `faces.el`, `mule-conf.el`,
///   `subr.el`), which the reader interns.
///
/// Attested GNU 31.1 startup for the original eighteen rows, string-only
/// probe (nothing in the probe form interns the names):
///
/// linux-gtk3: all eighteen => t; `fontsize` => nil, `access` => t.
/// macos-ns: all eighteen => t.
///
/// The additional `utf-16le-dos` row is generated from the preloaded
/// `utf-16le` definition (mule-conf.el:1420), whose omitted EOL property makes
/// coding.c:11453-11464 call make_subsidiaries (coding.c:10968-10983).
/// Its Linux string-only `(intern-soft name)` / nearby-name probe returned
/// `(t nil)`. macOS applicability follows that unconditional source path;
/// the new row has no macOS oracle observation. Its host mask is not an
/// attestation claim and adds no Windows exception.
#[cfg(feature = "test-support")]
const GNU_BOOT_EXTRA_DEFSYMS: &[GnuBootExtraDefsym] = &[
    GnuBootExtraDefsym {
        spelling: "wheel-down",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS | BOOT_EXTRA_WINDOWS,
        source_file: "lisp/mouse.el",
        source_line: 138,
        source_needle: "(5 . wheel-down)",
    },
    GnuBootExtraDefsym {
        spelling: "wheel-up",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS | BOOT_EXTRA_WINDOWS,
        source_file: "lisp/mouse.el",
        source_line: 138,
        source_needle: "(4 . wheel-up)",
    },
    GnuBootExtraDefsym {
        spelling: "wheel-left",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS | BOOT_EXTRA_WINDOWS,
        source_file: "lisp/mouse.el",
        source_line: 138,
        source_needle: "(6 . wheel-left)",
    },
    GnuBootExtraDefsym {
        spelling: "wheel-right",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS | BOOT_EXTRA_WINDOWS,
        source_file: "lisp/mouse.el",
        source_line: 138,
        source_needle: "(7 . wheel-right)",
    },
    GnuBootExtraDefsym {
        spelling: "condensed",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "src/font.c",
        source_line: 103,
        source_needle: "\"condensed\"",
    },
    GnuBootExtraDefsym {
        spelling: "expanded",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "src/font.c",
        source_line: 107,
        source_needle: "\"expanded\"",
    },
    GnuBootExtraDefsym {
        spelling: "reverse-italic",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "src/font.c",
        source_line: 90,
        source_needle: "\"reverse-italic\"",
    },
    GnuBootExtraDefsym {
        spelling: "reverse-oblique",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "src/font.c",
        source_line: 89,
        source_needle: "\"reverse-oblique\"",
    },
    GnuBootExtraDefsym {
        spelling: "frame-title-format",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "src/xdisp.c",
        source_line: 38656,
        source_needle: "\"frame-title-format\"",
    },
    GnuBootExtraDefsym {
        spelling: "icon-title-format",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "src/xdisp.c",
        source_line: 38664,
        source_needle: "\"icon-title-format\"",
    },
    GnuBootExtraDefsym {
        spelling: "tool-bar-style",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "src/xdisp.c",
        source_line: 38817,
        source_needle: "\"tool-bar-style\"",
    },
    GnuBootExtraDefsym {
        spelling: "lcms2",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "src/lcms.c",
        source_line: 601,
        source_needle: "intern_c_string (\"lcms2\")",
    },
    GnuBootExtraDefsym {
        spelling: "link",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "lisp/dnd.el",
        source_line: 545,
        source_needle: "'link",
    },
    GnuBootExtraDefsym {
        spelling: "unknown",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "lisp/format.el",
        source_line: 562,
        source_needle: "'unknown",
    },
    GnuBootExtraDefsym {
        spelling: "warning",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "lisp/faces.el",
        source_line: 3103,
        source_needle: "(defface warning",
    },
    GnuBootExtraDefsym {
        spelling: "underline",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "lisp/faces.el",
        source_line: 2458,
        source_needle: "(defface underline",
    },
    GnuBootExtraDefsym {
        spelling: "latin-1",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "lisp/international/mule-conf.el",
        source_line: 1371,
        source_needle: "'latin-1",
    },
    GnuBootExtraDefsym {
        spelling: "overriding-text-conversion-style",
        origin: GnuBootSpellingOrigin::Literal,
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "lisp/subr.el",
        source_line: 3968,
        source_needle: "(defvar overriding-text-conversion-style)",
    },
    GnuBootExtraDefsym {
        spelling: "utf-16le-dos",
        origin: GnuBootSpellingOrigin::CodingSubsidiary { base: "utf-16le" },
        host_mask: BOOT_EXTRA_LINUX | BOOT_EXTRA_MACOS,
        source_file: "lisp/international/mule-conf.el",
        source_line: 1420,
        source_needle: "(define-coding-system 'utf-16le",
    },
];

#[cfg(feature = "test-support")]
fn boot_extra_host_mask() -> u8 {
    if cfg!(windows) {
        BOOT_EXTRA_WINDOWS
    } else if cfg!(target_os = "macos") {
        BOOT_EXTRA_MACOS
    } else {
        BOOT_EXTRA_LINUX
    }
}

/// Whether GNU's startup obarray contains this spelling on the current
/// profile: either this profile compiles its `DEFSYM`, or a cited boot path
/// (preloaded Lisp/C initialization) interns it.
///
/// Test-support visibility: three core test files consume it to state the
/// startup membership contract; production keeps it crate-private.
#[cfg(feature = "test-support")]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn is_gnu_defsym_spelling_boot_member_for_this_profile(name: &str) -> bool {
    let table = gnu_defsyms_generated::GNU_DEFSYMS_BY_SPELLING;
    let Ok(index) = table.binary_search_by(|(spelling, _)| (*spelling).cmp(name)) else {
        // Not a DEFSYM spelling (a C DEFUN name or another boot symbol): this
        // table says nothing about absence, so the caller's ordinary
        // membership rule applies.
        return true;
    };
    if table[index].1.is_active() {
        return true;
    }
    let host = boot_extra_host_mask();
    GNU_BOOT_EXTRA_DEFSYMS.iter().any(|row| {
        // The citation fields are part of the row's validity, not decoration:
        // an allowlist entry without a well-formed GNU cite is not a boot
        // member. `boot_extra_citations_drift_tests` re-reads the pinned
        // source for the full check; this keeps the data self-describing in
        // every test-support build.
        row.spelling == name && row.host_mask & host != 0 && row.has_valid_citation_shape()
    })
}

/// Whether `name` is a DEFSYM spelling GNU removes, or never interns, before
/// the startup obarray is complete.
///
/// The set is the five `syms_of_*` `Funintern` calls (`get-file-char`,
/// `get-emacs-mule-file-char`, `outermost-restriction`,
/// `internal-interpreter-environment`, `print--unreadable-callback-buffer`)
/// plus `Qunbound`, which `define_symbol` deliberately leaves uninterned.
/// Generated from the same ledger as the boot table so a startup census can
/// consume one list instead of maintaining a second.
#[doc(hidden)]
pub fn is_gnu_startup_uninterned_spelling(name: &str) -> bool {
    gnu_defsyms_generated::GNU_UNINTERNED_SPELLINGS
        .binary_search(&name)
        .is_ok()
}
mod canonical_index;
#[cfg(feature = "test-support")]
pub mod parallel;
#[cfg(not(feature = "test-support"))]
pub(crate) mod parallel;
mod reclaim;
#[doc(hidden)]
pub use reclaim::{SymbolBirth, is_collectable_id, may_be_collectable_id};
pub(crate) use reclaim::{
    SymbolReclaimLock, free_symbol_id_count, live_heap_only_symbol_count, on_tagged_heap_drop,
    pin_collectable_symbol, release_unreached_slots, restore_refused_condemned_symbols,
    return_released_ids_to_free_list, symbol_birth_watermark, visit_collectable_symbol_births,
};
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use reclaim::{hold_symbol_registry_read_for_test, is_collectable_for_test};
#[cfg(test)]
#[allow(dead_code)]
// Staged P9.2/P9.3 shared intern-cache contract vocabulary tested by domain_tests.
pub(crate) mod shared;
#[cfg(not(feature = "test-support"))]
mod well_known;
#[cfg(feature = "test-support")]
pub mod well_known;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg(feature = "test-support")]
pub(crate) use well_known::NAMES as WELL_KNOWN_NAMES;
pub use well_known::{FIRST_ID as FIRST_WELL_KNOWN_SYM_ID, WellKnown};

use hashbrown::HashMap;
use parking_lot::RwLock;
use rustc_hash::{FxBuildHasher, FxHashMap};
use std::borrow::{Borrow, Cow};
use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::hash::{BuildHasher, Hash, Hasher};
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::heap_types::LispString;
use crate::tagged::value::TaggedValue;

/// A compact handle to a Lisp symbol object. Copy, 4 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[repr(transparent)]
pub struct SymId(pub(crate) u32);

impl SymId {
    /// The raw id. Reading the representation carries no authority — the id
    /// came from the interner either way — which is why this is a plain
    /// function; forging one is the authority, and that goes through the
    /// interner or [`SymId::from_raw`].
    #[inline]
    #[doc(hidden)]
    pub const fn to_raw(self) -> u32 {
        self.0
    }

    /// Re-wrap a raw symbol id (peer seal N8).
    ///
    /// # Safety
    ///
    /// `id` must come from this process's interner or from an image remap
    /// that was validated during load: a forged or stale id that is later
    /// resolved indexes outside the interner's validated vocabulary.
    /// Round-tripping a `SymId` through its `u32` representation — JIT and
    /// AOT descriptors, pdump image words, `NonZero` niches — satisfies the
    /// contract, because the id originated from the interner.
    ///
    /// The split promotes this constructor to `pub` in the value crate;
    /// core's facade re-exports it at `pub(crate)`, so core's own surface
    /// does not widen.
    #[inline]
    #[doc(hidden)]
    pub const unsafe fn from_raw(id: u32) -> Self {
        Self(id)
    }
}

impl std::fmt::Debug for SymId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Resolve the symbol name so logs read `SymId(696 peculiar-error)`
        // instead of a bare id — otherwise a signal in a bug report is
        // undiagnosable. NEVER block: `Debug` can fire while this or another
        // thread holds the registry *write* lock (mid-intern), so a blocking
        // read could deadlock. `try_read` degrades to the id on contention.
        match global_symbol_registry().try_read() {
            Some(registry) => match registry.slot(*self) {
                Some(slot) => {
                    if slot.name != NO_NAME_ATOM {
                        let name = registry.names.resolve_lisp_string(slot.name);
                        write!(
                            f,
                            "SymId({} {})",
                            self.0,
                            format_lisp_symbol_name_for_diagnostic(name)
                        )
                    } else if let Some(value) = registry.resolve_name_value(*self)
                        && let Some(name) = value.as_lisp_string()
                    {
                        write!(
                            f,
                            "SymId({} {})",
                            self.0,
                            format_lisp_symbol_name_for_diagnostic(name)
                        )
                    } else {
                        write!(f, "SymId({})", self.0)
                    }
                }
                None => write!(f, "SymId({})", self.0),
            },
            None => write!(f, "SymId({})", self.0),
        }
    }
}

/// Render a symbol name into a UTF-8 diagnostic without discarding Lisp
/// character identity.
///
/// GNU's symbol printer walks the name as a Lisp string instead of first
/// requiring UTF-8. Rust log sinks cannot carry Emacs byte8 or non-Unicode
/// characters directly, so preserve them with a fixed-width `\xNN` notation
/// that ordinary symbol escaping cannot produce. In particular, a unibyte
/// `C3 A9` name must stay `\xC3\xA9`; it is not the multibyte Unicode name `é`.
fn format_lisp_symbol_name_for_diagnostic(name: &LispString) -> String {
    fn push_char(out: &mut String, code: u32, confusing_prefix: bool) {
        if confusing_prefix {
            out.push('\\');
        }
        if crate::emacs_char::char_byte8_p(code) {
            let byte = crate::emacs_char::char_to_byte8(code);
            write!(out, "\\x{byte:02X}").expect("write to String");
            return;
        }

        let Some(ch) = char::from_u32(code) else {
            write!(out, "\\x{{{code:X}}}").expect("write to String");
            return;
        };
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => {
                write!(out, "\\x{{{code:X}}}").expect("write to String");
            }
            '"' | '\'' | ';' | '#' | '(' | ')' | ',' | '`' | '[' | ']' | ' ' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }

    if name.is_empty() {
        return "##".to_string();
    }

    let bytes = name.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut confusing_prefix = symbol_name_confusing(bytes);
    if !name.is_multibyte() {
        for &byte in bytes {
            push_char(
                &mut out,
                crate::emacs_char::unibyte_to_char(byte),
                confusing_prefix,
            );
            confusing_prefix = false;
        }
        return out;
    }

    let mut pos = 0;
    while pos < bytes.len() {
        let (code, len) = crate::emacs_char::string_char(&bytes[pos..]);
        push_char(&mut out, code.code(), confusing_prefix);
        confusing_prefix = false;
        pos += len;
    }
    out
}

#[doc(hidden)]
pub fn format_symbol_name_for_diagnostic(symbol: SymId) -> String {
    // The LIVE Lisp-visible name object where one exists, not the immutable
    // atom: GNU permits `aset` on a symbol's name string and a diagnostic must
    // show the mutation (`symbol_diagnostics_use_the_lisp_visible_name_object`).
    //
    // This used to call `resolve_sym_lisp_name`, which DIVERGENCES.md 167
    // deleted because it flattened both cases into one `&'static LispString` --
    // sound for the leaked atom, a lie for the GC-managed object. The typed
    // view is the replacement: hold it, and take the borrow at the point of
    // use, exactly as GNU reaches for `SDATA` only after `s1 = SYMBOL_NAME (s1)`
    // (src/fns.c:344-353).
    let name = resolve_lisp_visible_symbol_name(symbol);
    format_lisp_symbol_name_for_diagnostic(name.text())
}

/// Whether an unescaped symbol spelling would be read as something other than
/// that symbol. Shared by the Lisp printer and UTF-8 diagnostic renderer so
/// their escaping rules cannot drift.
#[doc(hidden)]
pub fn symbol_name_confusing(bytes: &[u8]) -> bool {
    let Some(&first) = bytes.first() else {
        return false;
    };

    let signed = matches!(first, b'+' | b'-');
    let after_sign = usize::from(signed);
    let number_like_start = bytes
        .get(after_sign)
        .is_some_and(|byte| byte.is_ascii_digit() || *byte == b'.');

    (number_like_start && emacs_decimal_number_consumes_all(bytes))
        || first == b'?'
        || (first == b'.' && !bytes.get(1).is_some_and(|byte| byte.is_ascii_alphabetic()))
}

fn emacs_decimal_number_consumes_all(bytes: &[u8]) -> bool {
    let mut pos = 0usize;
    if matches!(bytes.get(pos), Some(b'+' | b'-')) {
        pos += 1;
    }

    let mut has_leading_digits = false;
    while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
        has_leading_digits = true;
        pos += 1;
    }

    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
    }

    let mut has_trailing_digits = false;
    while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
        has_trailing_digits = true;
        pos += 1;
    }

    let mut has_exponent = false;
    if matches!(bytes.get(pos), Some(b'e' | b'E')) {
        let exponent_start = pos;
        pos += 1;
        let exponent_sign_is_plus = bytes.get(pos) == Some(&b'+');
        if matches!(bytes.get(pos), Some(b'+' | b'-')) {
            pos += 1;
        }

        let exponent_digits_start = pos;
        while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }

        if pos > exponent_digits_start {
            has_exponent = true;
        } else if exponent_sign_is_plus
            && bytes
                .get(pos..pos + 3)
                .is_some_and(|suffix| suffix == b"INF" || suffix == b"NaN")
        {
            pos += 3;
            has_exponent = true;
        } else {
            pos = exponent_start;
        }
    }

    let float_syntax = has_trailing_digits || (has_leading_digits && has_exponent);
    pos == bytes.len() && (has_leading_digits || float_syntax)
}

/// A compact handle to a deduplicated symbol-name atom. Runtime-local only.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct NameId(pub(crate) u32);

pub const NIL_SYM_ID: SymId = SymId(0);

/// Number of symbols `SymbolRegistry::new` seeds before anything interns:
/// nil, t, the non-canonical `unbound` sentinel, then every well-known DEFSYM
/// spelling in [`WellKnown`] order. The pdump restore maps this whole prefix
/// by POSITION (see `restore_dump_symbol_table`), so the table's identities
/// are stable across dump/load.
pub(crate) const SEED_SYMBOL_COUNT: usize = 3 + WellKnown::COUNT;
const _: () = assert!(well_known::FIRST_ID as usize == 3);
pub const T_SYM_ID: SymId = SymId(1);
pub const UNBOUND_SYM_ID: SymId = SymId(2);

/// Number of symbol-name atoms stored in each non-moving allocation.
const NAME_ATOM_CHUNK: usize = 4096;

/// One frozen, property-free name atom in process-lifetime storage.
///
/// `NameAtomStorage::push` and sealed prepared publication construct this
/// reference after stripping properties and moving the string into a leaked slot.
/// Hash and equality inspect only its immutable bytes and representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
struct NameAtomRef(&'static LispString);

// SAFETY: construction is confined to the serial push and sealed prepared
// publication, both using leaked, property-free storage. The referenced
// string has no interval table, never moves or drops, and is never mutated after
// publication. Its bytes are owned by that leaked string or are immutable
// process-lifetime mapped/static storage, so they contain no heap-local Values.
unsafe impl Send for NameAtomRef {}
// SAFETY: the same frozen, property-free invariant permits concurrent reads;
// neither this wrapper nor any published name API exposes mutable access.
unsafe impl Sync for NameAtomRef {}

static_assertions::assert_impl_all!(NameAtomRef: Send, Sync, Copy, std::fmt::Debug);
static_assertions::assert_eq_size!(NameAtomRef, &'static LispString);
static_assertions::assert_eq_align!(NameAtomRef, &'static LispString);

impl Borrow<LispString> for NameAtomRef {
    fn borrow(&self) -> &LispString {
        self.0
    }
}

/// Append-only, process-lifetime storage for interned symbol names.
///
/// The symbol registry exposes name atoms as `&'static LispString`, so the
/// backing allocations are intentionally leaked just as the former per-name
/// `Box::leak` allocations were. Chunking removes one allocator allocation and
/// one `Vec` pointer per distinct name while preserving stable addresses.
struct NameAtomStorage {
    chunks: Vec<NonNull<LispString>>,
    len: usize,
}

// SAFETY: chunks are appended and initialized only through `&mut self`.
// `push` clears interval tables before publication, so no published atom owns
// heap-local Values. Atoms and their bytes are frozen; the leaked chunks never
// move or disappear. The enclosing global interner additionally uses its lock
// when accessing or extending this storage.
unsafe impl Send for NameAtomStorage {}
// SAFETY: shared access reads only initialized, frozen, property-free slots.
// New slots require `&mut self`; no published slot is ever changed or freed.
unsafe impl Sync for NameAtomStorage {}

static_assertions::assert_impl_all!(NameAtomStorage: Send, Sync);

impl NameAtomStorage {
    fn new() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    fn reserve(&mut self, additional: usize) {
        let required_chunks = self
            .len
            .saturating_add(additional)
            .div_ceil(NAME_ATOM_CHUNK);
        self.chunks
            .reserve(required_chunks.saturating_sub(self.chunks.len()));
    }

    fn push(&mut self, mut value: LispString) -> NameAtomRef {
        // Name atoms outlive every tagged heap. Exact Lisp name objects keep
        // their rooted text properties separately; the atom stores spelling
        // only, so it must never retain property Values from that heap.
        if value.has_intervals() {
            value.clear_intervals();
        }
        let chunk_index = self.len / NAME_ATOM_CHUNK;
        let slot_index = self.len % NAME_ATOM_CHUNK;
        if slot_index == 0 {
            let chunk = Box::<[LispString]>::new_uninit_slice(NAME_ATOM_CHUNK);
            let raw = Box::into_raw(chunk) as *mut MaybeUninit<LispString>;
            self.chunks.push(
                NonNull::new(raw.cast::<LispString>())
                    .expect("a non-empty Box allocation must not be null"),
            );
        }

        // SAFETY: `chunk_index` exists after the allocation above and
        // `slot_index` selects the next, as-yet-uninitialized slot. No slot is
        // ever written twice. The allocation is intentionally leaked and the
        // initialized value is never mutated, so the returned reference stays
        // valid for the remainder of the process.
        let slot = unsafe { self.chunks[chunk_index].as_ptr().add(slot_index) };
        // SAFETY: this is the next uninitialized slot in the leaked allocation;
        // its owner has exclusive access and the incoming string has no table.
        unsafe { slot.write(value) };
        self.len += 1;
        // SAFETY: the write initialized the slot. No mutable reference is ever
        // published, and the string, its property-free state and bytes live for
        // the process lifetime, establishing `NameAtomRef`'s invariant.
        NameAtomRef(unsafe { &*slot })
    }

    #[inline]
    fn get(&self, id: NameId) -> &'static LispString {
        let index = id.0 as usize;
        assert!(index < self.len, "invalid symbol name id {id:?}");
        let chunk_index = index / NAME_ATOM_CHUNK;
        let slot_index = index % NAME_ATOM_CHUNK;
        // SAFETY: the bounds check above proves this slot was initialized.
        // Chunks are leaked and initialized values never move or mutate.
        unsafe { &*self.chunks[chunk_index].as_ptr().add(slot_index) }
    }

    fn iter(&self) -> impl Iterator<Item = &'static LispString> + '_ {
        (0..self.len).map(|index| self.get(NameId(index as u32)))
    }
}

/// Character-count metadata used for GNU symbol-name identity.
/// Threading: immutable numeric metadata, containing no Lisp state.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct SymbolNameCharacterCount(usize);

impl From<&LispString> for SymbolNameCharacterCount {
    fn from(name: &LispString) -> Self {
        Self(name.schars())
    }
}

impl From<&str> for SymbolNameCharacterCount {
    fn from(name: &str) -> Self {
        Self(if name.is_ascii() {
            name.len()
        } else {
            name.chars().count()
        })
    }
}

/// Borrowed GNU symbol-name lookup metadata, before any string construction.
///
/// The declared character count and raw bytes remain distinct: constructing
/// an empty multibyte name can coalesce its count to zero. Threading: queries
/// stay confined to the borrowing mutator; no callback/GC point may outlive
/// their source borrow. They own no Lisp references and add no TLS state.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct SymbolNameQuery<'a> {
    bytes: &'a [u8],
    chars: SymbolNameCharacterCount,
    _mutator: std::marker::PhantomData<*const ()>,
}

impl<'a> SymbolNameQuery<'a> {
    #[doc(hidden)]
    pub fn new(bytes: &'a [u8], chars: crate::heap_types::GnuDeclaredCharacterCount) -> Self {
        Self {
            bytes,
            chars: SymbolNameCharacterCount(usize::from(chars)),
            _mutator: std::marker::PhantomData,
        }
    }

    #[doc(hidden)]
    pub fn as_bytes(self) -> &'a [u8] {
        self.bytes
    }

    #[doc(hidden)]
    pub fn matches(self, name: &LispString) -> bool {
        name.schars() == self.chars.0 && name.as_bytes() == self.bytes
    }
}

impl<'a> From<&'a LispString> for SymbolNameQuery<'a> {
    fn from(name: &'a LispString) -> Self {
        Self {
            bytes: name.as_bytes(),
            chars: SymbolNameCharacterCount::from(name),
            _mutator: std::marker::PhantomData,
        }
    }
}

/// A key referring only to append-only, immutable NameAtomStorage.
/// GNU `oblookup` compares character count and bytes, ignoring the MB flag
/// (`lread.c:4945`). This is deliberately separate from LispString Eq/Hash.
/// Threading: the referenced atom never moves or mutates; registry locking
/// serializes publication and map changes. It carries no mutator-owned Value.
#[derive(Clone, Copy, Debug)]
struct SymbolNameKey(NameAtomRef);

impl SymbolNameKey {
    fn name(self) -> &'static LispString {
        self.0.0
    }
}

impl PartialEq for SymbolNameKey {
    fn eq(&self, other: &Self) -> bool {
        self.name().schars() == other.name().schars()
            && self.name().as_bytes() == other.name().as_bytes()
    }
}

impl Eq for SymbolNameKey {}

impl Hash for SymbolNameKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name().as_bytes().hash(state);
        SymbolNameCharacterCount::from(self.name()).hash(state);
    }
}

static_assertions::assert_impl_all!(SymbolNameCharacterCount: Send, Sync);

/// Append-only string interner used only for symbol names.
pub(crate) struct StringInterner {
    strings: NameAtomStorage,
    map: HashMap<SymbolNameKey, NameId, FxBuildHasher>,
}

static_assertions::assert_impl_all!(StringInterner: Send, Sync);

impl Default for StringInterner {
    fn default() -> Self {
        Self::new()
    }
}

/// Preserve the existing canonical atom storage for ordinary ASCII names.
///
/// SymbolNameKey decides identity by SCHARS and bytes independently of this
/// storage choice. Fold only when the declared count equals the byte count:
/// supplied shorthand counts may differ even for ASCII payloads. The actual
/// Lisp-visible symbol-name object retains its original MB flag/properties.
pub(crate) fn normalize_symbol_name_lisp_string(s: &LispString) -> Cow<'_, LispString> {
    if s.schars() == s.sbytes() && s.is_ascii() && s.is_multibyte() {
        Cow::Owned(LispString::from_unibyte_slice(s.as_bytes()))
    } else {
        Cow::Borrowed(s)
    }
}

impl StringInterner {
    fn normalize_symbol_name_lisp_string<'a>(s: &'a LispString) -> Cow<'a, LispString> {
        normalize_symbol_name_lisp_string(s)
    }

    pub fn new() -> Self {
        Self {
            strings: NameAtomStorage::new(),
            map: HashMap::with_hasher(FxBuildHasher),
        }
    }

    fn reserve_additional_names(&mut self, additional: usize) {
        self.strings.reserve(additional);
        self.map.reserve(additional);
    }

    #[inline]
    fn hash_name_parts(&self, bytes: &[u8], chars: SymbolNameCharacterCount) -> u64 {
        // Match SymbolNameKey::hash exactly for allocation-free raw queries.
        let mut hasher = self.map.hasher().build_hasher();
        bytes.hash(&mut hasher);
        chars.hash(&mut hasher);
        hasher.finish()
    }

    #[inline]
    fn lookup_name_parts(&self, bytes: &[u8], chars: SymbolNameCharacterCount) -> Option<NameId> {
        let hash = self.hash_name_parts(bytes, chars);
        self.map
            .raw_entry()
            .from_hash(hash, |candidate| {
                candidate.name().schars() == chars.0 && candidate.name().as_bytes() == bytes
            })
            .map(|(_, id)| *id)
    }

    fn name_atom_from_str(s: &str) -> LispString {
        if s.is_ascii() {
            LispString::from_unibyte_slice(s.as_bytes())
        } else {
            LispString::from_utf8(s)
        }
    }

    /// Intern a symbol-name atom, returning its unique id.
    pub fn intern(&mut self, s: &str) -> NameId {
        let chars = SymbolNameCharacterCount::from(s);
        if let Some(idx) = self.lookup_name_parts(s.as_bytes(), chars) {
            return idx;
        }
        let atom = Self::name_atom_from_str(s);
        self.intern_lisp_string(&atom)
    }

    /// Intern a symbol-name atom from an exact Lisp string representation.
    pub fn intern_lisp_string(&mut self, s: &LispString) -> NameId {
        if let Some(idx) = self.lookup_name_parts(s.as_bytes(), SymbolNameCharacterCount::from(s)) {
            return idx;
        }
        let normalized = Self::normalize_symbol_name_lisp_string(s);
        let idx = NameId(self.strings.len() as u32);
        // Bit 31 (`symbol::SYMBOL_NAME_COLLECTABLE_BIT`) is reserved as the
        // collectable-uninterned cell tag on `LispSymbol::name`, with
        // `u32::MAX` (`SYMBOL_NAME_SENTINEL`) marking empty slots and
        // `u32::MAX - 1` (`SYMBOL_NAME_HEAP_ONLY_SENTINEL`) marking atom-free
        // `HeapOnly` collectable slots.
        debug_assert!(
            idx.0 < crate::symbol::SYMBOL_NAME_COLLECTABLE_BIT,
            "NameId space exhausted: a real symbol name collided with the \
             obarray collectable/sentinel tag bit (1 << 31)",
        );
        let interned = self.strings.push(normalized.into_owned());
        self.map.insert(SymbolNameKey(interned), idx);
        idx
    }

    /// Dump-table bulk intern from a validated, process-lifetime mapped
    /// `SymbolTable` entry (`bytes` is followed by a trailing NUL byte).
    ///
    /// Probes the interner map with a single hash before constructing any
    /// `LispString`, and folds plain multibyte-ASCII spellings directly to
    /// unibyte mapped storage without heap allocation.
    ///
    /// # Safety
    /// `name.bytes` must remain valid and immutable for the process lifetime
    /// and be immediately followed by a NUL byte (`0u8`).
    unsafe fn intern_dump_mapped_name(
        &mut self,
        name: BorrowedDumpSymbolName<'_>,
    ) -> Result<NameId, String> {
        let bytes = name.bytes;
        let chars = SymbolNameCharacterCount(name.size);
        let hash = self.hash_name_parts(bytes, chars);
        match self.map.raw_entry_mut().from_hash(hash, |candidate| {
            candidate.name().schars() == chars.0 && candidate.name().as_bytes() == bytes
        }) {
            hashbrown::hash_map::RawEntryMut::Occupied(entry) => Ok(*entry.get()),
            hashbrown::hash_map::RawEntryMut::Vacant(entry) => {
                let normalized_size_byte =
                    if name.size_byte >= 0 && name.size == bytes.len() && bytes.is_ascii() {
                        -1
                    } else {
                        name.size_byte
                    };
                let atom = unsafe {
                    LispString::from_mapped_bytes(
                        bytes.as_ptr(),
                        bytes.len(),
                        name.size,
                        normalized_size_byte,
                    )
                }
                .map_err(|err| format!("mapped symbol name bytes: {err}"))?;
                let idx = NameId(self.strings.len() as u32);
                debug_assert!(
                    idx.0 < crate::symbol::SYMBOL_NAME_COLLECTABLE_BIT,
                    "NameId space exhausted: a real symbol name collided with the \
                     obarray collectable/sentinel tag bit (1 << 31)",
                );
                let interned = self.strings.push(atom);
                entry.insert_hashed_nocheck(hash, SymbolNameKey(interned), idx);
                Ok(idx)
            }
        }
    }

    /// Dump-table bulk intern: `name` was written by a valid interner, so it
    /// is already normalized (debug-checked), and a mapped name's bytes stay
    /// mapped for the process lifetime — so the general path's deep
    /// `LispString::clone` (an allocation + byte copy per name, ~17k names at
    /// startup) is replaced by a header-word [`LispString::borrowed_alias`].
    /// Owned or interval-carrying names fall back to the general path.
    pub(crate) fn intern_dump_lisp_string(&mut self, name: &LispString) -> NameId {
        let Some(alias) =
            (if name.is_multibyte() && name.is_ascii() && name.schars() == name.sbytes() {
                name.borrowed_unibyte_ascii_alias()
            } else {
                debug_assert!(
                    matches!(
                        Self::normalize_symbol_name_lisp_string(name),
                        Cow::Borrowed(_)
                    ),
                    "dump symbol name arrived unnormalized"
                );
                name.borrowed_alias()
            })
        else {
            return self.intern_lisp_string(name);
        };
        let bytes = name.as_bytes();
        let chars = SymbolNameCharacterCount::from(name);
        // One hash per name: the probe and the insert share it. The lookup
        // followed by `map.insert` hashed every new dump name twice -- 18K
        // names per load.
        let hash = self.hash_name_parts(bytes, chars);
        match self.map.raw_entry_mut().from_hash(hash, |candidate| {
            candidate.name().schars() == chars.0 && candidate.name().as_bytes() == bytes
        }) {
            hashbrown::hash_map::RawEntryMut::Occupied(entry) => *entry.get(),
            hashbrown::hash_map::RawEntryMut::Vacant(entry) => {
                let idx = NameId(self.strings.len() as u32);
                debug_assert_ne!(
                    idx,
                    crate::symbol::SYMBOL_NAME_SENTINEL,
                    "NameId space exhausted: a real symbol name collided with the \
                     obarray empty-slot presence sentinel (u32::MAX)",
                );
                let interned = self.strings.push(alias);
                entry.insert_hashed_nocheck(hash, SymbolNameKey(interned), idx);
                idx
            }
        }
    }

    /// Number of interned name ids allocated so far.
    #[cfg(any(test, feature = "test-support"))]
    fn len(&self) -> usize {
        self.strings.len()
    }

    /// Look up a symbol-name atom without interning it.
    pub fn lookup(&self, s: &str) -> Option<NameId> {
        self.lookup_name_parts(s.as_bytes(), SymbolNameCharacterCount::from(s))
    }

    /// Look up a symbol-name atom without interning it.
    pub(crate) fn lookup_lisp_string(&self, s: &LispString) -> Option<NameId> {
        self.lookup_name_parts(s.as_bytes(), SymbolNameCharacterCount::from(s))
    }

    /// Look up raw supplied metadata without first constructing a Lisp string.
    pub(crate) fn lookup_name_query(&self, query: SymbolNameQuery<'_>) -> Option<NameId> {
        self.lookup_name_parts(query.bytes, query.chars)
    }

    /// Resolve a name id back to its string. Panics if id is invalid.
    #[inline]
    pub fn resolve(&self, id: NameId) -> &'static str {
        self.resolve_lisp_string(id)
            .as_utf8_str()
            .unwrap_or_else(|| panic!("symbol name {:?} is not valid UTF-8", id))
    }

    /// Resolve a name id back to its exact Lisp-string storage.
    #[inline]
    pub(crate) fn resolve_lisp_string(&self, id: NameId) -> &'static LispString {
        self.strings.get(id)
    }
}

/// Identity of the tagged heap that owns a Lisp-visible symbol name object.
///
/// Keeping this distinct from object identity makes it impossible to index the
/// per-heap root table with a raw object address (or vice versa).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(transparent)]
struct SymbolNameHeapId(usize);

/// Pointer identity of one Lisp-visible symbol name object.
///
/// `TaggedValue`'s `Eq`/`Hash` are structural, while GC roots are identities:
/// two equal strings must remain separate roots and one shared string must be
/// seeded only once.  This key makes that distinction explicit in the type.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(transparent)]
struct SymbolNameObjectId(usize);

impl SymbolNameObjectId {
    fn of(word: HeapNameWord) -> Self {
        Self(word.0)
    }

    fn word(self) -> HeapNameWord {
        HeapNameWord(self.0)
    }
}

/// The word of one heap's Lisp-visible symbol name object, as the
/// process-global registry stores it.
///
/// The registry is shared by every thread, so it cannot hold thread-confined
/// values. Each word is paired with the [`SymbolNameHeapId`] of the heap that
/// allocated it, is rooted for that heap by [`SymbolNameRootIndex`], and turns
/// back into a value only for a lookup made for that same heap.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
struct HeapNameWord(usize);

impl HeapNameWord {
    fn of(value: TaggedValue) -> Self {
        Self(value.bits())
    }

    /// The name object. Callers have matched the word's heap with the heap
    /// the lookup is for.
    fn value(self) -> TaggedValue {
        unsafe {
            /* SAFETY: value-internal construction from a real Value */
            TaggedValue::from_bits(self.0)
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct SymbolNameValue {
    word: HeapNameWord,
    heap_id: SymbolNameHeapId,
}

impl SymbolNameValue {
    /// The name object when it belongs to `heap_id`.
    fn value_in(self, heap_id: SymbolNameHeapId) -> Option<TaggedValue> {
        (self.heap_id == heap_id).then(|| self.word.value())
    }
}

/// Identity of a lazily materialized atom-backed symbol name.
///
/// A `SymId` is process-global while a Lisp string belongs to one tagged
/// heap.  Making both axes part of the key prevents a name object allocated by
/// one evaluator from being returned in another evaluator's heap.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct MaterializedSymbolNameKey {
    heap_id: SymbolNameHeapId,
    symbol: SymId,
}

/// The unique name objects that must be seeded for each live tagged heap.
///
/// Many uninterned symbols may deliberately share one exact name string (GNU
/// `make-symbol` preserves the argument object).  Root cardinality therefore
/// follows name-object identity, not symbol cardinality.
#[derive(Debug, Default)]
struct SymbolNameRootIndex {
    /// Per-heap map from symbol-name object identity (`HeapNameWord` bits) to
    /// holder count. A reclaimed symbol decrements the count and unroots the
    /// object once no remaining symbol names it, while keeping each bucket
    /// 16 bytes (`(SymbolNameObjectId, u32)`) for cache-dense GC root walks.
    by_heap: FxHashMap<SymbolNameHeapId, FxHashMap<SymbolNameObjectId, u32>>,
}

impl SymbolNameRootIndex {
    fn insert(&mut self, name: SymbolNameValue) {
        self.by_heap
            .entry(name.heap_id)
            .or_default()
            .entry(SymbolNameObjectId::of(name.word))
            .and_modify(|holders| *holders = holders.saturating_add(1))
            .or_insert(1);
    }

    /// Drop one symbol's use of NAME; the last use unroots the object.
    fn release(&mut self, name: SymbolNameValue) {
        let Some(by_object) = self.by_heap.get_mut(&name.heap_id) else {
            debug_assert!(false, "released a name of an unrooted heap");
            return;
        };
        let object_id = SymbolNameObjectId::of(name.word);
        let Some(holders) = by_object.get_mut(&object_id) else {
            debug_assert!(false, "released an unrooted symbol-name object");
            return;
        };
        *holders -= 1;
        if *holders == 0 {
            by_object.remove(&object_id);
            if by_object.is_empty() {
                self.by_heap.remove(&name.heap_id);
            }
        }
    }

    fn extend_roots(&self, roots: &mut Vec<TaggedValue>, heap_id: SymbolNameHeapId) {
        if let Some(by_object) = self.by_heap.get(&heap_id) {
            roots.extend(by_object.keys().map(|object_id| object_id.word().value()));
        }
    }

    #[cfg(all(any(test, feature = "test-support"), debug_assertions))]
    fn root_count(&self, heap_id: SymbolNameHeapId) -> usize {
        self.by_heap.get(&heap_id).map_or(0, FxHashMap::len)
    }
}

/// The name a freshly allocated symbol carries, stated at every construction
/// site so "no Lisp name object" is a claim rather than a forgotten argument.
///
/// GNU always retains a Lisp string object: `intern_driver` and `Fmake_symbol` both store
/// THE STRING OBJECT they were handed (lread.c:4705-4708), so `symbol-name`
/// returns it with its text properties, its multibyteness and any later
/// mutation intact. We additionally construct symbols from Rust text -- the
/// reader, the dumper, bootstrap -- where no Lisp object exists to store; those
/// sites use `AtomOnly` or an exact frozen `ReaderAtom`; the first Lisp-visible
/// `symbol-name` read materializes
/// one heap-local string from the atom and subsequent reads reuse it.
/// Sentinel [`NameId`] for [`SymbolNameOrigin::HeapOnly`] collectable
/// uninterned symbols that have not needed a process-lifetime name atom.
///
/// `NameId(u32::MAX)` is already reserved globally (see `SymbolCacheEntry`).
/// Sentinel `NameId` stored in `SymbolSlot::name` for `HeapOnly` symbols whose
/// process-lifetime `StringInterner` atom has not been materialized.
///
/// Intentionally shares the `u32::MAX` sentinel value with
/// `symbol::SYMBOL_NAME_SENTINEL` (never a valid `StringInterner` index);
/// `LispSymbol` cells for `HeapOnly` symbols use `SYMBOL_NAME_HEAP_ONLY_SENTINEL`
/// (`u32::MAX - 1`) so `LispSymbol::is_present()` remains a single compare
/// against `SYMBOL_NAME_SENTINEL`.
const NO_NAME_ATOM: NameId = NameId(u32::MAX);

#[derive(Clone, Copy, Debug)]
enum NewSymbolName {
    /// No Lisp string object was involved; the interned name atom is the whole
    /// of the symbol's name.
    AtomOnly,
    /// Reader/dump spelling that differs from its normalized unibyte-ASCII
    /// identity atom ONLY by being plain multibyte ASCII (`schars == sbytes`,
    /// `is_ascii()`, no properties). Kept in the existing 1-byte
    /// [`SymbolNameOrigin`] discriminant without allocating a duplicate atom
    /// or `reader_name_atoms` map entry (~13K dumped symbols at startup).
    MultibyteAsciiAtom,
    /// A reader-created, frozen spelling with a different representation from
    /// the identity atom. No Lisp caller can already hold this name object.
    ReaderAtom(NameAtomRef),
    /// GNU's case for permanent symbols: this string object IS the symbol's
    /// name, unconditionally rooted in `name_value_roots`.
    LispObject(SymbolNameValue),
    /// Collectable uninterned symbol whose exact Lisp string object is traced
    /// conditionally by the birth heap's collector without interning a
    /// process-lifetime name atom or adding an entry to `name_value_roots`.
    HeapOnly(SymbolNameValue),
}

/// Storage selected for a symbol's first Lisp-visible name.
///
/// This discriminator lives in padding already present in [`SymbolSlot`].  It
/// avoids probing both sparse object tables for every symbol-name read while
/// keeping heap-local pointers out of the process-global dense symbol array.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum SymbolNameOrigin {
    AtomOnly,
    MultibyteAsciiAtom,
    ReaderAtom,
    LispObject,
    HeapOnly,
}

/// The Lisp-visible name of a symbol, keeping GNU's two ownership cases
/// distinct at the type boundary.
///
/// Lisp-created symbols retain the exact mutable string object supplied to
/// `intern` or `make-symbol`. Symbols synthesized by the reader, dumper, or
/// Rust bootstrap begin with only a process-lifetime immutable name atom.  A
/// Lisp-visible read can borrow that atom while filtering, then materialize one
/// cached heap object when it must return a value.  Callers must not silently
/// substitute the atom once an object exists: GNU `symbol-name` and every
/// primitive built on it observe later mutation of the object.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum LispVisibleSymbolName {
    LispObject(TaggedValue),
    Atom {
        symbol: SymId,
        string: &'static LispString,
    },
}

impl LispVisibleSymbolName {
    /// Borrow the name string, for no longer than this view lives.
    ///
    /// GNU spells the same coercion `s1 = SYMBOL_NAME (s1)` and only then
    /// reaches for `SDATA (s1)` (`src/fns.c:344-353`): what travels between
    /// statements is the Lisp OBJECT, and the byte pointer is taken at the
    /// point of use.  This is that, in types.  The object arm holds a
    /// `TaggedValue`, so the borrow is reborrowed from `&self` and cannot
    /// outlive the view; only the atom arm is genuinely `'static`, and it says
    /// so in its own field rather than in the return type of both.
    #[doc(hidden)]
    pub fn text(&self) -> &LispString {
        match self {
            Self::LispObject(value) => value
                .as_lisp_string()
                .expect("a registered symbol name object remains a string"),
            Self::Atom { string, .. } => string,
        }
    }
}

impl NewSymbolName {
    fn origin(self) -> SymbolNameOrigin {
        match self {
            Self::AtomOnly => SymbolNameOrigin::AtomOnly,
            Self::MultibyteAsciiAtom => SymbolNameOrigin::MultibyteAsciiAtom,
            Self::ReaderAtom(_) => SymbolNameOrigin::ReaderAtom,
            Self::LispObject(_) => SymbolNameOrigin::LispObject,
            Self::HeapOnly(_) => SymbolNameOrigin::HeapOnly,
        }
    }

    /// Adopt a Lisp string object as a new symbol's name, as GNU's
    /// `Fmake_symbol (string)` does.
    fn from_lisp_object(value: TaggedValue) -> Self {
        let heap_id = crate::tagged::gc::current_tagged_heap_identity()
            .expect("a Lisp symbol name value requires an installed tagged heap");
        Self::LispObject(SymbolNameValue {
            word: HeapNameWord::of(value),
            heap_id: SymbolNameHeapId(heap_id),
        })
    }

    /// Adopt a Lisp string object for a collectable uninterned symbol without
    /// interning a permanent name atom or pinning it in `name_value_roots`.
    fn from_heap_only_object(value: TaggedValue) -> Self {
        let heap_id = crate::tagged::gc::current_tagged_heap_identity()
            .expect("a Lisp symbol name value requires an installed tagged heap");
        Self::HeapOnly(SymbolNameValue {
            word: HeapNameWord::of(value),
            heap_id: SymbolNameHeapId(heap_id),
        })
    }
}

mod symbol_slots;

pub(in crate::intern) use symbol_slots::{SymbolSlot, SymbolSlotState, SymbolSlots};

/// Whether the collector may reclaim a symbol once nothing reaches it.
///
/// GNU sweeps every unmarked symbol that is not in the obarray
/// (`sweep_symbols`, alloc.c). Neomacs reclaims only the uninterned symbols
/// Lisp creates (`make-symbol`, the reader's `#:`, `intern` into another
/// obarray): those are reachable only through Lisp values of the heap that
/// made them, which its collector marks. Symbols Rust code creates may be held
/// in Rust statics the collector never sees, so they stay permanent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
#[doc(hidden)]
pub enum SymbolLifetime {
    /// Lives for the process.
    Permanent,
    /// Reclaimed by the birth heap's full collection once unmarked.
    Collectable,
}

#[doc(hidden)]
pub struct DumpedSymbolTable {
    names: Vec<LispString>,
    symbol_names: Vec<u32>,
    canonical: Vec<bool>,
    multibyte_ascii: Vec<bool>,
}

impl DumpedSymbolTable {
    /// Transfer the existing dump data without exposing mutable fields.
    #[inline]
    #[doc(hidden)]
    pub fn into_parts(self) -> (Vec<LispString>, Vec<u32>, Vec<bool>) {
        (self.names, self.symbol_names, self.canonical)
    }

    /// Transfer dump data including per-symbol multibyte-ASCII representation
    /// flags, allowing file pdumps to omit duplicate multibyte-ASCII name
    /// entries.
    #[inline]
    #[doc(hidden)]
    pub fn into_parts_with_multibyte_ascii(
        self,
    ) -> (Vec<LispString>, Vec<u32>, Vec<bool>, Vec<bool>) {
        (
            self.names,
            self.symbol_names,
            self.canonical,
            self.multibyte_ascii,
        )
    }
}

/// Borrowed view of one symbol-name entry inside a mapped pdump `SymbolTable`
/// section, avoiding temporary `Vec<LispString>` allocation during startup.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct BorrowedDumpSymbolName<'a> {
    pub bytes: &'a [u8],
    pub size: usize,
    pub size_byte: i64,
}

/// Borrowed metadata for one symbol slot inside a mapped pdump `SymbolTable`
/// section.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct BorrowedDumpSymbolEntry {
    pub name_id: u32,
    pub canonical: bool,
    pub multibyte_ascii: bool,
}

#[derive(Debug)]
#[doc(hidden)]
pub struct RestoredDumpSymbolTable {
    names: Vec<NameId>,
    symbols: Vec<SymId>,
}

impl RestoredDumpSymbolTable {
    /// Transfer the validated restore maps as owned data.
    #[inline]
    #[doc(hidden)]
    pub fn into_parts(self) -> (Vec<NameId>, Vec<SymId>) {
        (self.names, self.symbols)
    }
}

/// Process-global registry of Lisp symbols.
///
/// Ids are dense. A slot is reused only after the collector reclaimed its
/// collectable uninterned symbol (see [`SymbolLifetime`] and `reclaim`).
struct SymbolRegistry {
    names: StringInterner,
    symbols: SymbolSlots,
    canonical: canonical_index::CanonicalIndex,
    /// Exact heap string objects used as symbol names when Lisp supplies one
    /// directly. GNU stores that object in the symbol, so `(symbol-name
    /// (make-symbol NAME))` is `eq` to NAME and sees later string mutation.
    /// Keeping this rare case out of `SymbolSlot` makes every ordinary symbol
    /// substantially smaller.
    name_values: FxHashMap<SymId, SymbolNameValue>,
    /// Reader spellings are immutable, property-free and not observable until
    /// first materialization. Keep encoding separate from normalized identity.
    reader_name_atoms: FxHashMap<SymId, NameAtomRef>,
    reader_name_storage: NameAtomStorage,
    /// Per-heap Lisp objects lazily created for symbols whose name originated
    /// as a Rust/process-lifetime atom.  GNU always stores one Lisp string in
    /// every symbol; this cache supplies the equivalent object without making
    /// every process-global [`SymbolSlot`] carry a heap-local pointer.
    materialized_name_values: FxHashMap<MaterializedSymbolNameKey, HeapNameWord>,
    /// Per-heap set of exact Lisp name objects. This is deliberately indexed
    /// by object identity rather than symbol id: many uninterned symbols can
    /// share one name object, and seeding it once is sufficient.
    name_value_roots: SymbolNameRootIndex,
    /// Uninterned symbols the collector may reclaim, with their birth heap.
    collectable: reclaim::CollectableSymbols,
}

impl Default for SymbolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug)]
enum ReaderSymbolKind {
    Canonical,
    Uninterned(SymbolLifetime),
}

/// The one seed-publication path for the process-global registry.
///
/// [`SeedPublication`] has a private field and lives in this child module, so
/// no other module (test or production) can forge the capability that
/// [`canonical_index::CanonicalIndex::publish_seeded`] requires. A test-local
/// registry therefore cannot call `publish_seeded` at all: the type rejects
/// it, and the runtime `debug_assert` is gone.
mod global_publication {
    use super::*;

    pub(in crate::intern) struct SeedPublication(());

    /// The process-wide registry and the only place a [`SeedPublication`] is
    /// minted.
    ///
    /// The `OnceLock` lives here, with the constructor, so a second
    /// `Global`-publication registry cannot be built elsewhere: the only way
    /// to obtain one is this accessor, whose `get_or_init` runs the seed
    /// publication once.
    pub(in crate::intern) fn registry() -> &'static RwLock<SymbolRegistry> {
        static GLOBAL_SYMBOL_REGISTRY: OnceLock<RwLock<SymbolRegistry>> = OnceLock::new();
        GLOBAL_SYMBOL_REGISTRY.get_or_init(|| {
            let mut registry = SymbolRegistry::seeded();
            let token = SeedPublication(());
            registry.canonical.publish_seeded(token, &registry.symbols);
            RwLock::new(registry)
        })
    }
}

impl SymbolRegistry {
    fn new() -> Self {
        Self::seeded()
    }

    fn seeded() -> Self {
        let mut registry = Self {
            names: StringInterner::new(),
            symbols: SymbolSlots::new(),
            canonical: canonical_index::CanonicalIndex::local(),
            name_values: FxHashMap::default(),
            reader_name_atoms: FxHashMap::default(),
            reader_name_storage: NameAtomStorage::new(),
            materialized_name_values: FxHashMap::default(),
            name_value_roots: SymbolNameRootIndex::default(),
            collectable: reclaim::CollectableSymbols::default(),
        };
        let nil_name = registry.names.intern("nil");
        let nil_id = registry.alloc_symbol(nil_name, true, NewSymbolName::AtomOnly);
        debug_assert_eq!(nil_id, NIL_SYM_ID);

        let t_name = registry.names.intern("t");
        let t_id = registry.alloc_symbol(t_name, true, NewSymbolName::AtomOnly);
        debug_assert_eq!(t_id, T_SYM_ID);

        let unbound_name = registry.names.intern("unbound");
        let unbound_id = registry.alloc_symbol(unbound_name, false, NewSymbolName::AtomOnly);
        debug_assert_eq!(unbound_id, UNBOUND_SYM_ID);

        // GNU's DEFSYM statics: seed every well-known spelling, in table
        // order, before anything else can intern. The assigned id must equal
        // the table's compile-time id; a mismatch would silently misread every
        // C-side fixed symbol, so this is a release assert, not a debug assert.
        for variant in WellKnown::VARIANTS {
            let name = registry.names.intern(variant.name());
            let id = registry.alloc_symbol(name, true, NewSymbolName::AtomOnly);
            assert_eq!(
                id,
                variant.id(),
                "well-known symbol seeding diverged for {}",
                variant.name()
            );
        }

        registry
    }

    fn alloc_symbol(&mut self, name: NameId, canonical: bool, name_value: NewSymbolName) -> SymId {
        self.alloc_symbol_with_lifetime(name, canonical, name_value, SymbolLifetime::Permanent)
    }

    fn alloc_symbol_with_lifetime(
        &mut self,
        name: NameId,
        canonical: bool,
        name_value: NewSymbolName,
        lifetime: SymbolLifetime,
    ) -> SymId {
        let id = self.alloc_symbol_slot(name, canonical, name_value, lifetime);
        self.canonical
            .insert_published(name, id, canonical, &mut self.symbols);
        id
    }

    /// Dump-restore allocation: the slot and the name map are written with
    /// publication off; [`canonical_index::RestoreBatch`] publishes every
    /// restored bit once at the end of the restore.
    fn alloc_symbol_restored(
        &mut self,
        name: NameId,
        canonical: bool,
        name_value: NewSymbolName,
        batch: &mut canonical_index::RestoreBatch,
    ) -> SymId {
        let id = self.alloc_symbol_slot(name, canonical, name_value, SymbolLifetime::Permanent);
        self.canonical
            .insert_restored(batch, name, id, canonical, &mut self.symbols);
        id
    }

    /// Shared slot allocation. The caller publishes the canonical bit.
    fn alloc_symbol_slot(
        &mut self,
        name: NameId,
        canonical: bool,
        name_value: NewSymbolName,
        lifetime: SymbolLifetime,
    ) -> SymId {
        // GNU `syms_of_alloc` `symbols-consed` (`src/alloc.c:7429`) counts
        // every symbol object, interned or uninterned; this is the one place
        // a symbol id is handed out.
        crate::value::add_wrapping(crate::tagged::gc::MemoryUseCountSlot::Symbols, 1);
        let birth_heap = if lifetime == SymbolLifetime::Collectable && !canonical {
            match name_value {
                NewSymbolName::LispObject(name_value) | NewSymbolName::HeapOnly(name_value) => {
                    Some(name_value.heap_id)
                }
                NewSymbolName::AtomOnly
                | NewSymbolName::MultibyteAsciiAtom
                | NewSymbolName::ReaderAtom(_) => {
                    crate::tagged::gc::current_tagged_heap_identity().map(SymbolNameHeapId)
                }
            }
        } else {
            None
        };
        let effective_lifetime = if birth_heap.is_some() {
            SymbolLifetime::Collectable
        } else {
            SymbolLifetime::Permanent
        };
        let origin = name_value.origin();
        let id = match self.collectable.take_free_id() {
            Some(id) => {
                self.symbols.reuse_unpublished(
                    id,
                    name,
                    origin,
                    SymbolSlotState::Live,
                    effective_lifetime,
                );
                id
            }
            None => self.symbols.push_unpublished(
                name,
                origin,
                SymbolSlotState::Live,
                effective_lifetime,
            ),
        };
        let heap_only_name = match name_value {
            NewSymbolName::HeapOnly(nv) => Some(nv.word),
            _ => None,
        };
        if let Some(heap) = birth_heap {
            self.collectable.note_birth(id, heap, heap_only_name);
        }
        match name_value {
            NewSymbolName::LispObject(name_value) => {
                let old = self.name_values.insert(id, name_value);
                debug_assert!(old.is_none(), "new symbol id already had a name value");
                self.name_value_roots.insert(name_value);
            }
            NewSymbolName::HeapOnly(name_value) => {
                let old = self.name_values.insert(id, name_value);
                debug_assert!(old.is_none(), "new symbol id already had a name value");
            }
            NewSymbolName::ReaderAtom(atom) => {
                self.reader_name_atoms.insert(id, atom);
            }
            NewSymbolName::AtomOnly | NewSymbolName::MultibyteAsciiAtom => {}
        }
        id
    }

    fn slot(&self, id: SymId) -> Option<&SymbolSlot> {
        self.symbols
            .get(id)
            .filter(|slot| slot.state == SymbolSlotState::Live)
    }

    /// Number of symbol ids allocated so far: the current `SymId` span.
    fn symbol_span(&self) -> usize {
        self.symbols.len()
    }

    /// Number of interned name ids allocated so far: the current `NameId` span.
    #[cfg(any(test, feature = "test-support"))]
    fn name_span(&self) -> usize {
        self.names.len()
    }

    fn intern(&mut self, s: &str) -> SymId {
        let name = self.names.intern(s);
        if let Some(existing) = self.canonical.get(name) {
            return existing;
        }
        self.alloc_symbol(name, true, NewSymbolName::AtomOnly)
    }

    fn intern_lisp_string(&mut self, s: &LispString) -> SymId {
        let name = self.names.intern_lisp_string(s);
        if let Some(existing) = self.canonical.get(name) {
            return existing;
        }
        self.alloc_symbol(name, true, NewSymbolName::AtomOnly)
    }

    fn make_uninterned_symbol(&mut self, s: &str) -> SymId {
        let name = self.names.intern(s);
        self.alloc_symbol(name, false, NewSymbolName::AtomOnly)
    }

    fn make_uninterned_symbol_lisp_string(&mut self, s: &LispString) -> SymId {
        let name = self.names.intern_lisp_string(s);
        self.alloc_symbol(name, false, NewSymbolName::AtomOnly)
    }

    /// GNU `Fintern` on a Lisp string: return the canonical symbol of that
    /// name, and when this call is the one that CREATES it, adopt the argument
    /// as the symbol's name object (lread.c:4796-4805 -> `intern_driver` ->
    /// `Fmake_symbol (string)`). An already-interned symbol keeps the name it
    /// was created with, so the argument's text properties stay invisible --
    /// GNU reaches `intern_driver` only when `oblookup` found nothing.
    ///
    /// Name IDENTITY still runs through the normalized name atom, so a unibyte
    /// and an ascii-only multibyte spelling name the same symbol either way;
    /// only which string object `symbol-name` hands back is at stake here.
    fn intern_lisp_value(&mut self, name_value: TaggedValue) -> SymId {
        let name = self
            .names
            .intern_lisp_string(name_value.as_lisp_string().expect("string name"));
        if let Some(existing) = self.canonical.get(name) {
            return existing;
        }
        self.alloc_symbol(name, true, NewSymbolName::from_lisp_object(name_value))
    }

    fn make_uninterned_symbol_with_name_value(
        &mut self,
        name_value: TaggedValue,
        lifetime: SymbolLifetime,
    ) -> SymId {
        if lifetime == SymbolLifetime::Collectable {
            debug_assert!(name_value.is_string(), "symbol name value must be a string");
            return self.alloc_symbol_with_lifetime(
                NO_NAME_ATOM,
                false,
                NewSymbolName::from_heap_only_object(name_value),
                SymbolLifetime::Collectable,
            );
        }
        let name = self
            .names
            .intern_lisp_string(name_value.as_lisp_string().expect("string name"));
        self.alloc_symbol_with_lifetime(
            name,
            false,
            NewSymbolName::from_lisp_object(name_value),
            lifetime,
        )
    }

    /// A reader token has no pre-existing Lisp string identity to retain.
    /// Freeze only a representation that the identity atom would normalize;
    /// plain multibyte-ASCII tokens record [`NewSymbolName::MultibyteAsciiAtom`]
    /// in the existing slot tag without allocating a duplicate atom or map entry.
    fn reader_name_origin(&mut self, name: LispString, identity: NameId) -> NewSymbolName {
        assert!(
            !name.has_intervals(),
            "reader symbol names carry no properties"
        );
        let atom = self.names.resolve_lisp_string(identity);
        if name.is_multibyte() == atom.is_multibyte()
            && name.character_count_kind() == atom.character_count_kind()
        {
            NewSymbolName::AtomOnly
        } else if name.is_multibyte()
            && !atom.is_multibyte()
            && name.is_ascii()
            && name.schars() == name.sbytes()
            && atom.schars() == atom.sbytes()
        {
            NewSymbolName::MultibyteAsciiAtom
        } else {
            NewSymbolName::ReaderAtom(self.reader_name_storage.push(name))
        }
    }

    fn restored_reader_name_origin(
        &mut self,
        exact: &LispString,
        identity: NameId,
    ) -> NewSymbolName {
        let atom = self.names.resolve_lisp_string(identity);
        if exact.is_multibyte() == atom.is_multibyte()
            && exact.character_count_kind() == atom.character_count_kind()
        {
            NewSymbolName::AtomOnly
        } else if exact.is_multibyte()
            && !atom.is_multibyte()
            && exact.is_ascii()
            && exact.schars() == exact.sbytes()
            && atom.schars() == atom.sbytes()
        {
            assert!(
                !exact.has_intervals(),
                "reader symbol names carry no properties"
            );
            NewSymbolName::MultibyteAsciiAtom
        } else {
            // The comparison above already proves the exact representation
            // differs from its identity atom; freeze it without repeating the
            // atom lookup or count-kind/encoding checks.
            assert!(
                !exact.has_intervals(),
                "reader symbol names carry no properties"
            );
            NewSymbolName::ReaderAtom(
                self.reader_name_storage
                    .push(exact.borrowed_alias().unwrap_or_else(|| exact.clone())),
            )
        }
    }

    /// Promote a [`SymbolNameOrigin::MultibyteAsciiAtom`] slot lazily into a
    /// `'static` [`SymbolNameOrigin::ReaderAtom`] when a caller needs a
    /// borrowed `&'static LispString` view (e.g., `resolve_lisp_visible_symbol_name`).
    fn ensure_multibyte_ascii_reader_atom(&mut self, id: SymId) -> &'static LispString {
        let slot = self.slot(id).expect("valid symbol id");
        if slot.name_origin == SymbolNameOrigin::ReaderAtom {
            return self
                .reader_name_atoms
                .get(&id)
                .expect("reader name atom exists")
                .0;
        }
        debug_assert_eq!(slot.name_origin, SymbolNameOrigin::MultibyteAsciiAtom);
        let atom = self.names.resolve_lisp_string(slot.name);
        let multibyte = atom.borrowed_multibyte_ascii_alias().unwrap_or_else(|| {
            LispString::from_utf8(
                std::str::from_utf8(atom.as_bytes()).expect("plain ASCII symbol atom"),
            )
        });
        let stored = self.reader_name_storage.push(multibyte);
        self.reader_name_atoms.insert(id, stored);
        self.symbols
            .set_name_origin(id, SymbolNameOrigin::ReaderAtom);
        stored.0
    }

    fn intern_reader_name(&mut self, name: LispString, kind: ReaderSymbolKind) -> SymId {
        let identity = self.names.intern_lisp_string(&name);
        let (canonical, lifetime) = match kind {
            ReaderSymbolKind::Canonical => (true, SymbolLifetime::Permanent),
            ReaderSymbolKind::Uninterned(lifetime) => (false, lifetime),
        };
        if canonical && let Some(existing) = self.canonical.get(identity) {
            return existing;
        }
        let origin = self.reader_name_origin(name, identity);
        self.alloc_symbol_with_lifetime(identity, canonical, origin, lifetime)
    }

    fn try_resolve_name_template(&self, id: SymId) -> Option<&'static LispString> {
        let slot = self.slot(id).expect("valid symbol id");
        match slot.name_origin {
            SymbolNameOrigin::ReaderAtom => Some(
                self.reader_name_atoms
                    .get(&id)
                    .expect("reader name atom exists")
                    .0,
            ),
            // Lazy promotion on rare Lisp-visible template reads avoids
            // populating `reader_name_atoms` for ~13K multibyte-ASCII symbols
            // at pdump load.
            SymbolNameOrigin::MultibyteAsciiAtom => None,
            SymbolNameOrigin::AtomOnly
            | SymbolNameOrigin::LispObject
            | SymbolNameOrigin::HeapOnly => self.try_resolve_lisp_string(id),
        }
    }

    #[cfg(test)]
    fn resolve_name_template(&self, id: SymId) -> Cow<'static, LispString> {
        let slot = self.slot(id).expect("valid symbol id");
        match slot.name_origin {
            SymbolNameOrigin::ReaderAtom => Cow::Borrowed(
                self.reader_name_atoms
                    .get(&id)
                    .expect("reader name atom exists")
                    .0,
            ),
            SymbolNameOrigin::MultibyteAsciiAtom => {
                let atom = self.names.resolve_lisp_string(slot.name);
                Cow::Owned(atom.borrowed_multibyte_ascii_alias().unwrap_or_else(|| {
                    LispString::from_utf8(
                        std::str::from_utf8(atom.as_bytes()).expect("plain ASCII symbol atom"),
                    )
                }))
            }
            SymbolNameOrigin::AtomOnly
            | SymbolNameOrigin::LispObject
            | SymbolNameOrigin::HeapOnly => Cow::Borrowed(
                self.try_resolve_lisp_string(id)
                    .expect("symbol name atom must be materialized before resolve_name_template"),
            ),
        }
    }

    fn lookup(&self, s: &str) -> Option<SymId> {
        let name = self.names.lookup(s)?;
        self.canonical.get(name)
    }

    fn lookup_lisp_string(&self, s: &LispString) -> Option<SymId> {
        let name = self.names.lookup_lisp_string(s)?;
        self.canonical.get(name)
    }

    #[inline]
    fn is_canonical_id(&self, id: SymId) -> bool {
        self.slot(id)
            .map(|slot| slot.canonical.get())
            .unwrap_or(false)
    }

    #[inline]
    fn is_tls_cacheable_id(&self, id: SymId) -> bool {
        self.slot(id)
            .is_some_and(|slot| slot.lifetime == SymbolLifetime::Permanent)
    }

    #[inline]
    fn resolve(&self, id: SymId) -> &'static str {
        self.resolve_lisp_string(id)
            .as_utf8_str()
            .unwrap_or_else(|| panic!("symbol name {:?} is not valid UTF-8", id))
    }

    /// A symbol's NAME ATOM: process-lifetime, byte-exact, and the footing
    /// symbol identity is decided on. Never the Lisp name object.
    ///
    /// The two must not be conflated. The atom lives for the process, so
    /// callers may cache it as `&'static` (`thread_local_resolve` does); the
    /// name object is an ordinary GC-managed heap string belonging to one heap,
    /// and handing it out here would let a `&'static` outlive it. Lisp-visible
    /// name reads go through [`Self::resolve_name_value`] instead, which is
    /// what `symbol-name` prefers.
    #[inline]
    fn try_resolve_lisp_string(&self, id: SymId) -> Option<&'static LispString> {
        let slot = self
            .slot(id)
            .unwrap_or_else(|| panic!("invalid symbol id {:?}", id));
        if slot.name == NO_NAME_ATOM {
            return None;
        }
        Some(self.names.resolve_lisp_string(slot.name))
    }

    #[inline]
    fn resolve_lisp_string(&self, id: SymId) -> &'static LispString {
        self.try_resolve_lisp_string(id)
            .expect("symbol name atom must be materialized before resolve_lisp_string")
    }

    /// Lazily intern a process-lifetime name atom for a `HeapOnly` symbol when
    /// a legacy `&'static` or `NameId` API explicitly requests one.
    fn ensure_name_atom(&mut self, id: SymId) -> NameId {
        let Some(slot) = self.slot(id) else {
            panic!("invalid symbol id {:?}", id);
        };
        if slot.name != NO_NAME_ATOM {
            return slot.name;
        }
        let name_id = if let Some(nv) = self.name_values.get(&id).copied() {
            let val = nv.word.value();
            if let Some(ls) = val.as_lisp_string() {
                self.names.intern_lisp_string(ls)
            } else {
                debug_assert!(
                    false,
                    "HeapOnly symbol {id:?} name value is not a Lisp string"
                );
                self.names.intern("")
            }
        } else {
            debug_assert!(
                false,
                "HeapOnly symbol {id:?} missing exact Lisp string name value"
            );
            self.names.intern("")
        };
        self.symbols.set_name(id, name_id);
        name_id
    }

    #[inline]
    fn resolve_name_value_in_heap(
        &self,
        id: SymId,
        heap_id: SymbolNameHeapId,
    ) -> Option<TaggedValue> {
        let slot = self
            .slot(id)
            .unwrap_or_else(|| panic!("invalid symbol id {:?}", id));
        if matches!(
            slot.name_origin,
            SymbolNameOrigin::LispObject | SymbolNameOrigin::HeapOnly
        ) {
            note_exact_symbol_name_value_probe();
            if let Some(value) = self
                .name_values
                .get(&id)
                .and_then(|name_value| name_value.value_in(heap_id))
            {
                return Some(value);
            }
        }

        note_materialized_symbol_name_value_probe();
        self.materialized_name_values
            .get(&MaterializedSymbolNameKey {
                heap_id,
                symbol: id,
            })
            .map(|word| word.value())
    }

    #[inline]
    fn resolve_name_value(&self, id: SymId) -> Option<TaggedValue> {
        let heap_id = crate::tagged::gc::current_tagged_heap_identity().map(SymbolNameHeapId)?;
        self.resolve_name_value_in_heap(id, heap_id)
    }

    #[inline]
    fn try_resolve_lisp_visible_name(&self, id: SymId) -> Option<LispVisibleSymbolName> {
        if let Some(value) = self.resolve_name_value(id) {
            debug_assert!(
                value.is_string(),
                "a registered symbol name object remains a string"
            );
            Some(LispVisibleSymbolName::LispObject(value))
        } else {
            Some(LispVisibleSymbolName::Atom {
                symbol: id,
                string: self.try_resolve_name_template(id)?,
            })
        }
    }

    #[inline]
    fn resolve_or_materialize_lisp_visible_name(&mut self, id: SymId) -> LispVisibleSymbolName {
        if let Some(name) = self.try_resolve_lisp_visible_name(id) {
            return name;
        }
        if self.slot(id).expect("valid symbol id").name_origin
            == SymbolNameOrigin::MultibyteAsciiAtom
        {
            let string = self.ensure_multibyte_ascii_reader_atom(id);
            return LispVisibleSymbolName::Atom { symbol: id, string };
        }
        let atom = self.ensure_name_atom(id);
        LispVisibleSymbolName::Atom {
            symbol: id,
            string: self.names.resolve_lisp_string(atom),
        }
    }

    #[inline]
    fn try_name_id(&self, id: SymId) -> Option<NameId> {
        let name = self
            .slot(id)
            .unwrap_or_else(|| panic!("invalid symbol id {:?}", id))
            .name;
        (name != NO_NAME_ATOM).then_some(name)
    }

    #[inline]
    #[cfg(test)]
    fn name_id(&self, id: SymId) -> NameId {
        self.try_name_id(id)
            .expect("symbol name atom must be materialized before name_id")
    }

    #[inline]
    fn resolve_name(&self, id: NameId) -> &'static str {
        self.names.resolve(id)
    }

    #[inline]
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn resolve_name_lisp_string(&self, id: NameId) -> &'static LispString {
        self.names.resolve_lisp_string(id)
    }

    fn dump_symbol_table(&self) -> DumpedSymbolTable {
        let mut names: Vec<_> = self.names.strings.iter().map(LispString::clone).collect();
        let mut symbol_names = Vec::with_capacity(self.symbols.len());
        let mut canonical = Vec::with_capacity(self.symbols.len());
        let mut multibyte_ascii = Vec::with_capacity(self.symbols.len());
        for (index, slot) in self.symbols.as_slice().iter().enumerate() {
            if slot.state != SymbolSlotState::Live {
                // Image ids are positions in this table, so a reclaimed or
                // condemned slot keeps its place. Nothing live names it; the
                // restored placeholder is an unreferenced uninterned symbol.
                symbol_names.push(0);
                canonical.push(false);
                multibyte_ascii.push(false);
                continue;
            }
            let mut is_mb_ascii = false;
            let name_index = match slot.name_origin {
                SymbolNameOrigin::MultibyteAsciiAtom => {
                    is_mb_ascii = true;
                    slot.name.0
                }
                SymbolNameOrigin::ReaderAtom => {
                    let exact = self.reader_name_atoms[&SymId(index as u32)].0;
                    let atom = self.names.resolve_lisp_string(slot.name);
                    if exact.is_multibyte()
                        && !atom.is_multibyte()
                        && exact.is_ascii()
                        && exact.schars() == exact.sbytes()
                        && atom.schars() == atom.sbytes()
                    {
                        is_mb_ascii = true;
                        slot.name.0
                    } else {
                        let index = u32::try_from(names.len()).expect("dump name index fits u32");
                        names.push(exact.clone());
                        index
                    }
                }
                SymbolNameOrigin::HeapOnly => {
                    let name_val = self.name_values[&SymId(index as u32)].word.value();
                    let exact = name_val
                        .as_lisp_string()
                        .expect("live HeapOnly symbol carries a string name");
                    let index = u32::try_from(names.len()).expect("dump name index fits u32");
                    names.push(exact.clone());
                    index
                }
                SymbolNameOrigin::AtomOnly | SymbolNameOrigin::LispObject => slot.name.0,
            };
            symbol_names.push(name_index);
            canonical.push(slot.canonical.get());
            multibyte_ascii.push(is_mb_ascii);
        }
        DumpedSymbolTable {
            names,
            symbol_names,
            canonical,
            multibyte_ascii,
        }
    }

    /// Verify that `runtime_name` is a plain unibyte ASCII identity atom with
    /// matching character and byte counts before tagging a restored symbol as
    /// [`NewSymbolName::MultibyteAsciiAtom`]. Rejects malformed dumps whose
    /// `multibyte_ascii` flag targets a non-ASCII, multibyte, or
    /// declared-char-count atom.
    fn validate_multibyte_ascii_atom(
        &self,
        runtime_name: NameId,
        slot: usize,
    ) -> Result<NewSymbolName, String> {
        let atom = self.names.resolve_lisp_string(runtime_name);
        if !atom.is_multibyte() && atom.as_bytes().is_ascii() && atom.schars() == atom.sbytes() {
            Ok(NewSymbolName::MultibyteAsciiAtom)
        } else {
            Err(format!(
                "pdump symbol metadata is inconsistent: symbol slot {slot} sets multibyte_ascii on non-unibyte-ASCII atom"
            ))
        }
    }

    #[cfg(test)]
    fn restore_dump_symbol_table(
        &mut self,
        names: &[LispString],
        symbol_names: &[u32],
        canonical: Option<&[bool]>,
    ) -> Result<RestoredDumpSymbolTable, String> {
        self.restore_dump_symbol_table_with_flags(names, symbol_names, canonical, None)
    }

    fn restore_dump_symbol_table_with_flags(
        &mut self,
        names: &[LispString],
        symbol_names: &[u32],
        canonical: Option<&[bool]>,
        multibyte_ascii: Option<&[bool]>,
    ) -> Result<RestoredDumpSymbolTable, String> {
        self.names.reserve_additional_names(names.len());
        self.symbols.reserve(symbol_names.len());
        let mut name_remap = Vec::with_capacity(names.len());
        for name in names {
            name_remap.push(self.names.intern_dump_lisp_string(name));
        }

        let derived_flags;
        let canonical = match canonical {
            Some(flags) if flags.len() == symbol_names.len() => flags,
            Some([]) => {
                derived_flags = derive_legacy_canonical_flags_from_names(names, symbol_names)?;
                &derived_flags
            }
            None => {
                derived_flags = derive_legacy_canonical_flags_from_names(names, symbol_names)?;
                &derived_flags
            }
            Some(flags) => {
                return Err(format!(
                    "pdump symbol metadata is inconsistent: {} symbols but {} canonical flags",
                    symbol_names.len(),
                    flags.len()
                ));
            }
        };

        if let Some(mb_flags) = multibyte_ascii
            && !mb_flags.is_empty()
            && mb_flags.len() != symbol_names.len()
        {
            return Err(format!(
                "pdump symbol metadata is inconsistent: {} symbols but {} multibyte-ascii flags",
                symbol_names.len(),
                mb_flags.len()
            ));
        }

        if symbol_names.len() != canonical.len() {
            return Err(format!(
                "pdump symbol metadata is inconsistent: {} symbols but {} canonical flags",
                symbol_names.len(),
                canonical.len()
            ));
        }

        self.canonical
            .reserve(canonical.iter().filter(|&&flag| flag).count());

        // One publication section for the whole restore. The slot bits and
        // the name map are written below with publication off; the collector
        // bits are published once, after every restored id is known.
        let mut restore = self.canonical.begin_restore(self.symbols.len());

        // The dump slot already claiming each runtime name as canonical, as
        // slot + 1 (0 = none), indexed by the runtime `NameId`: every name
        // was interned above, and name ids are dense indices into the name
        // table. A hash map here cost an insert per canonical symbol -- 18K
        // per load.
        let mut dump_canonical_slots: Vec<u32> = vec![0; self.names.strings.len()];
        let mut claim_canonical = |name: NameId, slot: usize| -> Option<usize> {
            let cell = &mut dump_canonical_slots[name.0 as usize];
            let previous = (*cell != 0).then(|| *cell as usize - 1);
            *cell = slot as u32 + 1;
            previous
        };

        // Seed-prefix position map (see comment below).
        let seed_prefix: Vec<(NameId, bool)> = self
            .symbols
            .as_slice()
            .iter()
            .take(SEED_SYMBOL_COUNT)
            .map(|live| (live.name, live.canonical.get()))
            .collect();
        let seed_position_map =
            |slot: usize, runtime_name: NameId, is_canonical: bool| -> Option<SymId> {
                let (live_name, live_canonical) = *seed_prefix.get(slot)?;
                (live_name == runtime_name && live_canonical == is_canonical)
                    .then_some(SymId(slot as u32))
            };

        let symbol_remap = symbol_names
            .iter()
            .copied()
            .zip(canonical.iter().copied())
            .enumerate()
            .map(|(slot, (dump_name_id, is_canonical))| {
                let runtime_name = name_remap
                    .get(dump_name_id as usize)
                    .copied()
                    .ok_or_else(|| {
                        format!(
                            "pdump symbol metadata is inconsistent: symbol name id {} out of range for {} names",
                            dump_name_id,
                            names.len()
                        )
                    })?;
                let is_mb_ascii = multibyte_ascii
                    .and_then(|flags| flags.get(slot).copied())
                    .unwrap_or(false);
                if is_mb_ascii {
                    self.validate_multibyte_ascii_atom(runtime_name, slot)?;
                }
                if let Some(seed_id) = seed_position_map(slot, runtime_name, is_canonical) {
                    if is_canonical
                        && let Some(previous_slot) =
                            claim_canonical(runtime_name, slot)
                    {
                        return Err(format!(
                            "pdump symbol metadata is inconsistent: canonical symbol slots {} and {} both name {}",
                            previous_slot,
                            slot,
                            self.names.resolve(runtime_name)
                        ));
                    }
                    return Ok(seed_id);
                }
                if is_canonical {
                    if let Some(previous_slot) = claim_canonical(runtime_name, slot) {
                        return Err(format!(
                            "pdump symbol metadata is inconsistent: canonical symbol slots {} and {} both name {}",
                            previous_slot,
                            slot,
                            self.names.resolve(runtime_name)
                        ));
                    }
                    if let Some(existing) = self.canonical.get(runtime_name) {
                        return Ok(existing);
                    }
                    let origin = if is_mb_ascii {
                        NewSymbolName::MultibyteAsciiAtom
                    } else {
                        let exact = &names[dump_name_id as usize];
                        self.restored_reader_name_origin(exact, runtime_name)
                    };
                    Ok::<SymId, String>(self.alloc_symbol_restored(
                        runtime_name,
                        true,
                        origin,
                        &mut restore,
                    ))
                } else {
                    let origin = if is_mb_ascii {
                        NewSymbolName::MultibyteAsciiAtom
                    } else {
                        let exact = &names[dump_name_id as usize];
                        self.restored_reader_name_origin(exact, runtime_name)
                    };
                    Ok::<SymId, String>(self.alloc_symbol_restored(
                        runtime_name,
                        false,
                        origin,
                        &mut restore,
                    ))
                }
            })
            .collect::<Result<Vec<_>, _>>();

        self.canonical.publish_restored(restore, &self.symbols);
        let symbol_remap = symbol_remap?;

        Ok(RestoredDumpSymbolTable {
            names: name_remap,
            symbols: symbol_remap,
        })
    }

    /// Zero-copy restore directly from validated, process-lifetime mapped
    /// `SymbolTable` section iterators. Avoids temporary `Vec<LispString>`,
    /// `Vec<SymbolNameEntry>`, `Vec<SymbolEntry>`, `Vec<u32>`, and `Vec<bool>`
    /// allocations during file pdump load.
    ///
    /// # Safety
    /// Every [`BorrowedDumpSymbolName`] yielded by `names` must point to
    /// process-lifetime immutable bytes immediately followed by a NUL byte.
    unsafe fn restore_dump_symbol_table_mapped<'a>(
        &mut self,
        name_count: usize,
        mut next_name: impl FnMut(usize) -> Result<BorrowedDumpSymbolName<'a>, String>,
        symbol_count: usize,
        mut next_symbol: impl FnMut(usize) -> Result<BorrowedDumpSymbolEntry, String>,
    ) -> Result<RestoredDumpSymbolTable, String> {
        self.names.reserve_additional_names(name_count);
        self.symbols.reserve(symbol_count);

        // Sparse map of name slots whose exact representation differs from
        // their normalized identity atom. On compact dumps with
        // `SYMBOL_MULTIBYTE_ASCII_FLAG`, this map stays empty (0 bytes / 0
        // page faults vs 756 KB for a dense Vec).
        #[derive(Clone, Copy)]
        enum RestoredNameRepr<'a> {
            MultibyteAscii,
            Custom(BorrowedDumpSymbolName<'a>),
        }

        let mut name_remap = Vec::with_capacity(name_count);
        let mut special_name_reprs: FxHashMap<u32, RestoredNameRepr<'a>> = FxHashMap::default();
        for idx in 0..name_count {
            let entry = next_name(idx)?;
            let runtime_name = unsafe { self.names.intern_dump_mapped_name(entry)? };
            let is_multibyte = entry.size_byte >= 0;
            if is_multibyte {
                let atom = self.names.resolve_lisp_string(runtime_name);
                if !atom.is_multibyte()
                    && entry.size == entry.bytes.len()
                    && entry.bytes.is_ascii()
                    && atom.schars() == atom.sbytes()
                {
                    special_name_reprs.insert(idx as u32, RestoredNameRepr::MultibyteAscii);
                } else if !atom.is_multibyte()
                    || entry.size != atom.schars()
                    || !entry.bytes.is_ascii()
                    || entry.size != entry.bytes.len()
                {
                    let exact = unsafe {
                        LispString::from_mapped_bytes(
                            entry.bytes.as_ptr(),
                            entry.bytes.len(),
                            entry.size,
                            entry.size_byte,
                        )
                    }
                    .map_err(|err| format!("mapped symbol name bytes: {err}"))?;
                    if exact.is_multibyte() != atom.is_multibyte()
                        || exact.character_count_kind() != atom.character_count_kind()
                    {
                        special_name_reprs.insert(idx as u32, RestoredNameRepr::Custom(entry));
                    }
                }
            } else {
                let atom = self.names.resolve_lisp_string(runtime_name);
                if atom.is_multibyte() || entry.size != atom.schars() {
                    special_name_reprs.insert(idx as u32, RestoredNameRepr::Custom(entry));
                }
            }
            name_remap.push(runtime_name);
        }

        self.canonical.reserve(symbol_count);
        let mut restore = self.canonical.begin_restore(self.symbols.len());

        let mut dump_canonical_slots: Vec<u32> = vec![0; self.names.strings.len()];
        let mut claim_canonical = |name: NameId, slot: usize| -> Option<usize> {
            let cell = &mut dump_canonical_slots[name.0 as usize];
            let previous = (*cell != 0).then(|| *cell as usize - 1);
            *cell = slot as u32 + 1;
            previous
        };

        let seed_prefix: Vec<(NameId, bool)> = self
            .symbols
            .as_slice()
            .iter()
            .take(SEED_SYMBOL_COUNT)
            .map(|live| (live.name, live.canonical.get()))
            .collect();
        let seed_position_map =
            |slot: usize, runtime_name: NameId, is_canonical: bool| -> Option<SymId> {
                let (live_name, live_canonical) = *seed_prefix.get(slot)?;
                (live_name == runtime_name && live_canonical == is_canonical)
                    .then_some(SymId(slot as u32))
            };

        let mut symbol_remap = Vec::with_capacity(symbol_count);
        let mut result: Result<(), String> = Ok(());
        for slot in 0..symbol_count {
            let entry = match next_symbol(slot) {
                Ok(entry) => entry,
                Err(err) => {
                    result = Err(err);
                    break;
                }
            };
            let Some(&runtime_name) = name_remap.get(entry.name_id as usize) else {
                result = Err(format!(
                    "pdump symbol metadata is inconsistent: symbol name id {} out of range for {} names",
                    entry.name_id, name_count
                ));
                break;
            };
            if entry.multibyte_ascii
                && let Err(err) = self.validate_multibyte_ascii_atom(runtime_name, slot)
            {
                result = Err(err);
                break;
            }
            if let Some(seed_id) = seed_position_map(slot, runtime_name, entry.canonical) {
                if entry.canonical
                    && let Some(previous_slot) = claim_canonical(runtime_name, slot)
                {
                    result = Err(format!(
                        "pdump symbol metadata is inconsistent: canonical symbol slots {} and {} both name {}",
                        previous_slot,
                        slot,
                        self.names.resolve(runtime_name)
                    ));
                    break;
                }
                symbol_remap.push(seed_id);
                continue;
            }
            if entry.canonical {
                if let Some(previous_slot) = claim_canonical(runtime_name, slot) {
                    result = Err(format!(
                        "pdump symbol metadata is inconsistent: canonical symbol slots {} and {} both name {}",
                        previous_slot,
                        slot,
                        self.names.resolve(runtime_name)
                    ));
                    break;
                }
                if let Some(existing) = self.canonical.get(runtime_name) {
                    symbol_remap.push(existing);
                    continue;
                }
            }
            let origin = if entry.multibyte_ascii {
                NewSymbolName::MultibyteAsciiAtom
            } else if special_name_reprs.is_empty() {
                NewSymbolName::AtomOnly
            } else {
                match special_name_reprs.get(&entry.name_id).copied() {
                    None => NewSymbolName::AtomOnly,
                    Some(RestoredNameRepr::MultibyteAscii) => NewSymbolName::MultibyteAsciiAtom,
                    Some(RestoredNameRepr::Custom(raw)) => {
                        let exact = match unsafe {
                            LispString::from_mapped_bytes(
                                raw.bytes.as_ptr(),
                                raw.bytes.len(),
                                raw.size,
                                raw.size_byte,
                            )
                        } {
                            Ok(s) => s,
                            Err(err) => {
                                result = Err(format!("mapped symbol name bytes: {err}"));
                                break;
                            }
                        };
                        NewSymbolName::ReaderAtom(self.reader_name_storage.push(exact))
                    }
                }
            };
            let sym_id =
                self.alloc_symbol_restored(runtime_name, entry.canonical, origin, &mut restore);
            symbol_remap.push(sym_id);
        }

        // Publish on BOTH success and error paths (see `RestoreBatch` contract).
        self.canonical.publish_restored(restore, &self.symbols);
        result?;

        Ok(RestoredDumpSymbolTable {
            names: name_remap,
            symbols: symbol_remap,
        })
    }

    #[inline]
    fn canonical_symbol_for_name(&self, name: NameId) -> Option<SymId> {
        self.canonical.get(name)
    }

    fn unintern_canonical_symbol(&mut self, id: SymId) -> bool {
        let (canonical, name) = {
            let Some(slot) = self.symbols.get(id) else {
                return false;
            };
            (slot.canonical.get(), slot.name)
        };
        if !canonical {
            return false;
        }
        if self.canonical.get(name) != Some(id) {
            return false;
        }
        self.canonical.remove_published(name, id, &mut self.symbols);
        true
    }

    fn collect_name_value_roots(&self, roots: &mut Vec<TaggedValue>, heap_id: usize) {
        let heap_id = SymbolNameHeapId(heap_id);
        // Cross-check the identity set against the authoritative per-symbol
        // metadata in debug tests. The production root walk stays O(unique
        // name objects), independent of how many symbols share each object.
        #[cfg(all(any(test, feature = "test-support"), debug_assertions))]
        {
            let mut unique = FxHashMap::default();
            for (&id, name_value) in self.name_values.iter() {
                if name_value.heap_id != heap_id {
                    continue;
                }
                if self
                    .slot(id)
                    .is_some_and(|slot| slot.name_origin == SymbolNameOrigin::HeapOnly)
                {
                    // `HeapOnly` names are traced conditionally by the birth
                    // heap's collector, not unconditionally rooted here.
                    continue;
                }
                unique.insert(SymbolNameObjectId::of(name_value.word), name_value.word);
            }
            for value in self
                .materialized_name_values
                .iter()
                .filter_map(|(key, value)| (key.heap_id == heap_id).then_some(value))
            {
                unique.insert(SymbolNameObjectId::of(*value), *value);
            }
            assert_eq!(
                self.name_value_roots.root_count(heap_id),
                unique.len(),
                "per-heap name-object root index diverged"
            );
        }
        self.name_value_roots.extend_roots(roots, heap_id);
    }
}

// Dumped Lisp strings are immutable for this pass; their GC-aware interior
// mutability does not invalidate the temporary content-keyed map.
#[allow(clippy::mutable_key_type)]
fn derive_legacy_canonical_flags_from_names(
    names: &[LispString],
    symbol_names: &[u32],
) -> Result<Vec<bool>, String> {
    let mut seen = FxHashMap::default();
    symbol_names
        .iter()
        .copied()
        .map(|dump_name_id| {
            let name = names.get(dump_name_id as usize).ok_or_else(|| {
                format!(
                    "pdump symbol metadata is inconsistent: symbol name id {} out of range for {} names",
                    dump_name_id,
                    names.len()
                )
            })?;
            Ok(seen.insert(name.clone(), ()).is_none())
        })
        .collect()
}

fn global_symbol_registry() -> &'static RwLock<SymbolRegistry> {
    global_publication::registry()
}

/// The epoch positive canonical-name caches validate against. Removing a
/// canonical mapping publishes invalidation under the registry write guard;
/// readers load it with Acquire. Fresh intern/dump insertions preserve existing
/// mappings, and these caches never retain misses, so fresh insertions need no
/// bump on the serial path. Sealed C5 publication additionally advances once
/// per winning fresh registry ID, under its retained registry write guard;
/// existing-name hits and World-only membership/growth do not advance it.
/// The public dump-restore seam conservatively republishes invalidation
/// under the same write guard, including a partially failed restore.
/// Caches outside this module, including `TaggedValue::subr_from_sym_id`'s memo,
/// can use the same invalidation.
#[doc(hidden)]
pub fn symbol_registry_epoch_value() -> u64 {
    symbol_registry_epoch().load(Ordering::Acquire)
}

fn symbol_registry_epoch() -> &'static AtomicU64 {
    static SYMBOL_REGISTRY_EPOCH: AtomicU64 = AtomicU64::new(0);
    &SYMBOL_REGISTRY_EPOCH
}

#[doc(hidden)]
pub fn dump_runtime_interner() -> DumpedSymbolTable {
    let registry = global_symbol_registry().read();
    registry.dump_symbol_table()
}

#[doc(hidden)]
pub fn restore_runtime_interner(
    names: &[LispString],
    symbol_names: &[u32],
    canonical: Option<&[bool]>,
) -> Result<RestoredDumpSymbolTable, String> {
    restore_runtime_interner_with_flags(names, symbol_names, canonical, None)
}

#[doc(hidden)]
pub fn restore_runtime_interner_with_flags(
    names: &[LispString],
    symbol_names: &[u32],
    canonical: Option<&[bool]>,
    multibyte_ascii: Option<&[bool]>,
) -> Result<RestoredDumpSymbolTable, String> {
    let mut registry = global_symbol_registry().write();
    let restored = registry.restore_dump_symbol_table_with_flags(
        names,
        symbol_names,
        canonical,
        multibyte_ascii,
    );
    // The current restore merges an append-only registry. Publish anyway at
    // this boundary so fixed-symbol cells cannot retain an ID across a dump
    // restore, including one which made partial progress before an error.
    symbol_registry_epoch().fetch_add(1, Ordering::AcqRel);
    restored
}

/// Zero-copy runtime interner restore from validated, process-lifetime mapped
/// `SymbolTable` section slices.
///
/// # Safety
/// Every [`BorrowedDumpSymbolName`] yielded by `next_name` must point to
/// process-lifetime immutable bytes immediately followed by a NUL byte (`0u8`).
#[doc(hidden)]
pub unsafe fn restore_runtime_interner_mapped<'a>(
    name_count: usize,
    next_name: impl FnMut(usize) -> Result<BorrowedDumpSymbolName<'a>, String>,
    symbol_count: usize,
    next_symbol: impl FnMut(usize) -> Result<BorrowedDumpSymbolEntry, String>,
) -> Result<RestoredDumpSymbolTable, String> {
    let mut registry = global_symbol_registry().write();
    let restored = unsafe {
        registry.restore_dump_symbol_table_mapped(name_count, next_name, symbol_count, next_symbol)
    };
    symbol_registry_epoch().fetch_add(1, Ordering::AcqRel);
    restored
}

/// Number of symbol ids allocated so far, including reclaimed ids waiting on
/// the free list.
#[doc(hidden)]
pub fn symbol_span_total() -> usize {
    global_symbol_registry().read().symbol_span()
}

/// Number of permanent name atoms interned in `StringInterner`.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn name_span_total() -> usize {
    global_symbol_registry().read().name_span()
}

/// Intern a string using the global runtime symbol registry.
#[inline]
pub fn intern(s: &str) -> SymId {
    #[cfg(any(test, feature = "test-support"))]
    {
        INTERN_CALLS.set(INTERN_CALLS.get() + 1);
        INTERN_CALL_NAMES.with(|names| names.borrow_mut().push(s.to_owned()));
    }
    ensure_thread_local_cache_epoch_current();
    if let Some(sym_id) = thread_local_interned_str(s) {
        return sym_id;
    }
    let mut registry = global_symbol_registry().write();
    let sym_id = registry.intern(s);
    let canonical_name = registry.resolve(sym_id);
    drop(registry);
    thread_local_record_interned_str(canonical_name, sym_id);
    sym_id
}

/// A validated computed ASCII spelling for the ordinary reader hit path.
///
/// Threading: this borrows immutable token bytes and owns no Lisp state. It
/// cannot represent a raw-byte or supplied-count symbol-name query.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct ValidatedAsciiName<'a>(&'a str);

/// The ordinary ASCII reader path does not accept non-ASCII spellings.
#[derive(Debug, thiserror::Error)]
#[error("reader symbol spelling is not ASCII")]
#[doc(hidden)]
pub struct NonAsciiReaderName;

impl<'a> TryFrom<&'a str> for ValidatedAsciiName<'a> {
    type Error = NonAsciiReaderName;

    #[inline]
    fn try_from(name: &'a str) -> Result<Self, Self::Error> {
        if name.is_ascii() {
            Ok(Self(name))
        } else {
            Err(NonAsciiReaderName)
        }
    }
}

/// Intern an ordinary reader spelling, deferring its exact representation to
/// canonical creation. GNU lread.c:4213-4253 returns a hit without retaining a
/// name; only a new symbol retains the source's encoding and character count.
///
/// `make_name` must reconstruct this same property-free computed ASCII token.
/// It runs under the registry write lock and must not execute Lisp, GC or
/// reenter the symbol registry. The reader supplies only its leaf token-copy
/// operation. The closure borrows its token; it does not construct a name on
/// either a positive-cache hit or an uncached canonical hit.
#[inline]
#[doc(hidden)]
pub fn intern_ascii_reader_name<F>(name: ValidatedAsciiName<'_>, make_name: F) -> SymId
where
    F: FnOnce() -> LispString,
{
    #[cfg(any(test, feature = "test-support"))]
    {
        // Account for this interner entry just like intern, including reader
        // hits that previously used the lookup-only entry point.
        INTERN_CALLS.set(INTERN_CALLS.get() + 1);
        INTERN_CALL_NAMES.with(|names| names.borrow_mut().push(name.0.to_owned()));
    }
    // Use exactly intern's existing epoch validation and positive cache. The
    // source-encoding decision belongs only to the cold creation closure.
    ensure_thread_local_cache_epoch_current();
    if let Some(id) = thread_local_interned_str(name.0) {
        return id;
    }
    intern_ascii_reader_name_uncached(name, make_name)
}

#[cold]
fn intern_ascii_reader_name_uncached<F>(name: ValidatedAsciiName<'_>, make_name: F) -> SymId
where
    F: FnOnce() -> LispString,
{
    let mut registry = global_symbol_registry().write();
    // Recheck canonical membership under the write lock. No negative result
    // from a dropped read lock is reused across a concurrent unintern/create.
    let id = if let Some(id) = registry.lookup(name.0) {
        id
    } else {
        let exact = make_name();
        debug_assert_eq!(exact.as_bytes(), name.0.as_bytes());
        debug_assert_eq!(exact.schars(), name.0.len());
        debug_assert!(!exact.has_intervals());
        registry.intern_reader_name(exact, ReaderSymbolKind::Canonical)
    };
    let canonical_name = registry.resolve(id);
    drop(registry);
    // As in intern, admission retains the epoch validated before lookup. A
    // concurrent invalidation between drop and admission is checked next use.
    thread_local_record_interned_str(canonical_name, id);
    id
}

/// Intern an exact Lisp-string name using the global runtime symbol registry.
#[inline]
pub fn intern_lisp_string(s: &LispString) -> SymId {
    let mut registry = global_symbol_registry().write();
    registry.intern_lisp_string(s)
}

/// Look up supplied name metadata without changing its character count.
#[inline]
pub(crate) fn lookup_interned_name_query(query: SymbolNameQuery<'_>) -> Option<SymId> {
    let registry = global_symbol_registry().read();
    let name = registry.names.lookup_name_query(query)?;
    registry.canonical.get(name)
}

/// Create an uninterned symbol using the global runtime symbol registry.
/// Always creates a new unique SymId, never reuses an existing one.
#[inline]
pub fn make_uninterned_symbol(s: &str) -> SymId {
    let mut registry = global_symbol_registry().write();
    registry.make_uninterned_symbol(s)
}

/// Create an uninterned symbol using an exact Lisp-string name.
#[inline]
pub fn make_uninterned_symbol_lisp_string(s: &LispString) -> SymId {
    let mut registry = global_symbol_registry().write();
    registry.make_uninterned_symbol_lisp_string(s)
}

/// Intern NAME_VALUE in the global obarray, adopting it as the new symbol's
/// exact name object when this call creates the symbol, matching GNU `intern`.
///
/// Prefer this over [`intern_lisp_string`] wherever the caller holds the Lisp
/// string OBJECT a symbol is being named from: `intern_lisp_string` keeps only
/// the name atom, which drops the string's text properties and its
/// multibyteness.
#[inline]
pub(crate) fn intern_lisp_value(name_value: TaggedValue) -> SymId {
    let mut registry = global_symbol_registry().write();
    registry.intern_lisp_value(name_value)
}

/// Intern a private, property-free reader spelling without eagerly allocating
/// a tagged-heap name. GNU's first spelling/encoding remains observable through
/// symbol-name; strings passed to Lisp intern/make-symbol use the object APIs.
#[doc(hidden)]
pub fn intern_reader_name(name: LispString) -> SymId {
    global_symbol_registry()
        .write()
        .intern_reader_name(name, ReaderSymbolKind::Canonical)
}

/// The reader's #: token likewise has no caller-owned string to adopt.
///
/// The symbol is [`SymbolLifetime::Permanent`]; the Lisp reader uses
/// [`make_collectable_uninterned_reader_symbol`].
#[doc(hidden)]
pub fn make_uninterned_reader_symbol(name: LispString) -> SymId {
    global_symbol_registry().write().intern_reader_name(
        name,
        ReaderSymbolKind::Uninterned(SymbolLifetime::Permanent),
    )
}

/// The Lisp reader's `#:NAME`: an uninterned symbol the collector reclaims
/// once the read form that holds it is garbage.
///
/// When a tagged heap is installed (the normal Lisp reader path), allocates a
/// heap string for `name` and uses [`SymbolNameOrigin::HeapOnly`] so repeated
/// `#:g1`, `#:g2`, ... reads never leak permanent atoms in `StringInterner`.
#[doc(hidden)]
pub fn make_collectable_uninterned_reader_symbol(name: LispString) -> SymId {
    if crate::tagged::gc::current_tagged_heap_identity().is_some() {
        let name_value = TaggedValue::heap_string(name);
        return make_collectable_uninterned_symbol_with_name_value(name_value);
    }
    global_symbol_registry().write().intern_reader_name(
        name,
        ReaderSymbolKind::Uninterned(SymbolLifetime::Collectable),
    )
}

/// Create an uninterned symbol that stores NAME_VALUE as its exact name
/// object, matching GNU `make-symbol`.
///
/// The symbol is [`SymbolLifetime::Permanent`]: Rust callers may keep it
/// where the collector cannot see it. Lisp-level creation uses
/// [`make_collectable_uninterned_symbol_with_name_value`].
#[inline]
pub fn make_uninterned_symbol_with_name_value(name_value: TaggedValue) -> SymId {
    let mut registry = global_symbol_registry().write();
    registry.make_uninterned_symbol_with_name_value(name_value, SymbolLifetime::Permanent)
}

/// GNU `make-symbol`: an uninterned symbol named by the NAME_VALUE object,
/// which the collector of the current heap reclaims once no Lisp value
/// reaches it. Only Lisp values may hold the result: a Rust static or side
/// table the collector does not trace would keep a reused id.
#[inline]
pub fn make_collectable_uninterned_symbol_with_name_value(name_value: TaggedValue) -> SymId {
    let mut registry = global_symbol_registry().write();
    registry.make_uninterned_symbol_with_name_value(name_value, SymbolLifetime::Collectable)
}

/// Look up the canonical interned symbol id for a string without interning it.
///
/// Successful UTF-8 queries share `intern`'s positive cache: the registry
/// lookup proves both bytes and computed character count match the immutable
/// name atom. Supplied-count Lisp-string queries use their separate APIs.
/// Threading: cached ids and process-lifetime spellings contain no Lisp heap
/// state. Each thread validates the existing shared registry epoch before use.
#[inline(always)]
pub fn lookup_interned(s: &str) -> Option<SymId> {
    ensure_thread_local_cache_epoch_current();
    if let Some(sym_id) = thread_local_interned_str(s) {
        return Some(sym_id);
    }
    let registry = global_symbol_registry().read();
    let sym_id = registry.lookup(s)?;
    let canonical_name = registry.resolve(sym_id);
    drop(registry);
    thread_local_record_interned_str(canonical_name, sym_id);
    Some(sym_id)
}

#[inline]
pub fn lookup_interned_lisp_string(s: &LispString) -> Option<SymId> {
    let registry = global_symbol_registry().read();
    registry.lookup_lisp_string(s)
}

#[derive(Clone, Copy)]
enum RegistryReadMode {
    Shared,
    Recursive,
}

#[inline]
fn is_canonical_id_with_mode(id: SymId, mode: RegistryReadMode) -> bool {
    ensure_thread_local_cache_epoch_current();
    if let Some(is_canonical) = thread_local_is_canonical(id) {
        return is_canonical;
    }
    let registry = match mode {
        RegistryReadMode::Shared => global_symbol_registry().read(),
        RegistryReadMode::Recursive => global_symbol_registry().read_recursive(),
    };
    let is_canonical = registry.is_canonical_id(id);
    let cacheable = registry.is_tls_cacheable_id(id);
    drop(registry);
    if cacheable {
        thread_local_record_canonical(id, is_canonical);
    }
    is_canonical
}

#[inline]
pub fn is_canonical_id(id: SymId) -> bool {
    is_canonical_id_with_mode(id, RegistryReadMode::Shared)
}

/// Collector-side [`is_canonical_id`].
///
/// The published canonical bit answers without the registry lock. That is the
/// permanent-owner scan: it visits symbol children on a thread whose TLS cache
/// is cold, and a recursive read per child is what showed up on the mark path.
/// An open publication, a torn read, or an id outside a published chunk falls
/// back to the recursive read. Registration and publication are one
/// transition, so the bit cannot disagree with the name map; a stopped
/// collector also cannot block behind a parked writer.
///
/// One exception: a pdump restore holds one publication section for its whole
/// duration, so a fallback during it waits on the registry write guard the
/// restore holds. The restore runs straight-line registry code with no
/// safepoint, so that wait is bounded by the restore itself.
pub(crate) use canonical_index::CanonicalBatchSnapshot;

#[inline]
pub(crate) fn is_canonical_id_for_gc(id: SymId) -> bool {
    reclaim::debug_assert_not_holding_reclaim_write_lock("is_canonical_id_for_gc");
    if let Some(is_canonical) = canonical_index::published(id) {
        // Debug-only cross-check: a published `false` must mean the registry
        // does not name this id. `try_read` keeps the check non-blocking; the
        // restore's own write guard is never held on this path (it runs no
        // collector check).
        #[cfg(debug_assertions)]
        if !is_canonical
            && let Some(registry) = global_symbol_registry().try_read()
            && let Some(slot) = registry.slot(id)
        {
            debug_assert_ne!(
                registry.canonical.get(slot.name),
                Some(id),
                "registry membership and the published bit disagree for {id:?}"
            );
        }
        return is_canonical;
    }
    is_canonical_id_with_mode(id, RegistryReadMode::Recursive)
}

#[inline]
#[doc(hidden)]
pub fn is_keyword_id(id: SymId) -> bool {
    ensure_thread_local_cache_epoch_current();
    if let Some(is_keyword) = thread_local_keyword(id) {
        return is_keyword;
    }
    let registry = global_symbol_registry().read();
    let (is_keyword, cacheable) = registry
        .slot(id)
        .map(|slot| {
            let is_kw = slot.canonical.get()
                && registry
                    .names
                    .resolve_lisp_string(slot.name)
                    .as_bytes()
                    .first()
                    .is_some_and(|byte| *byte == b':');
            (is_kw, slot.lifetime == SymbolLifetime::Permanent)
        })
        .unwrap_or((false, false));
    drop(registry);
    if cacheable {
        thread_local_record_keyword(id, is_keyword);
    }
    is_keyword
}

/// Return the raw `u32` word to store in `LispSymbol::name` when materializing
/// an obarray cell for `id`.
///
/// - Canonical and permanent symbols store their real `NameId` (`< 1 << 31`).
/// - Collectable `HeapOnly` uninterned symbols store
///   [`crate::symbol::SYMBOL_NAME_HEAP_ONLY_SENTINEL`] without interning a
///   process-lifetime `StringInterner` atom.
/// - Collectable uninterned symbols that already have a `NameId` store
///   `name.0 | SYMBOL_NAME_COLLECTABLE_BIT` so unconditional GC root scans
///   skip them in one compare (`raw < SYMBOL_NAME_COLLECTABLE_BIT`).
/// Scoped RAII reader that holds a single shared read lock over the global
/// symbol registry for resolving [`LispSymbol::name`] words during bulk
/// obarray reconstruction (`load_obarray`), avoiding two lock acquisitions and
/// TLS cache insertions per symbol (~36K locks per pdump load).
#[doc(hidden)]
pub struct SymbolSlotNameWordReader<'a> {
    registry: parking_lot::RwLockReadGuard<'a, SymbolRegistry>,
}

impl SymbolSlotNameWordReader<'_> {
    #[inline]
    #[doc(hidden)]
    pub fn name_word(&self, id: SymId) -> u32 {
        if let Some(slot) = self.registry.slot(id) {
            if slot.canonical.get() {
                if slot.name != NO_NAME_ATOM {
                    return slot.name.0;
                }
            } else {
                if slot.lifetime == SymbolLifetime::Collectable {
                    return if slot.name == NO_NAME_ATOM {
                        crate::symbol::SYMBOL_NAME_HEAP_ONLY_SENTINEL.0
                    } else {
                        slot.name.0 | crate::symbol::SYMBOL_NAME_COLLECTABLE_BIT
                    };
                }
                if slot.name != NO_NAME_ATOM {
                    return slot.name.0;
                }
            }
        }
        self.registry
            .try_name_id(id)
            .expect("symbol name atom must be materialized before obarray load")
            .0
    }
}

/// Acquire a scoped [`SymbolSlotNameWordReader`] for bulk obarray restore.
#[doc(hidden)]
pub fn open_symbol_slot_name_word_reader() -> SymbolSlotNameWordReader<'static> {
    SymbolSlotNameWordReader {
        registry: global_symbol_registry().read(),
    }
}

#[inline]
pub(crate) fn symbol_slot_name_word(id: SymId) -> u32 {
    if is_canonical_id(id) {
        return symbol_name_id(id).0;
    }
    {
        let registry = global_symbol_registry().read();
        if let Some(slot) = registry.slot(id) {
            if slot.lifetime == SymbolLifetime::Collectable {
                return if slot.name == NO_NAME_ATOM {
                    crate::symbol::SYMBOL_NAME_HEAP_ONLY_SENTINEL.0
                } else {
                    slot.name.0 | crate::symbol::SYMBOL_NAME_COLLECTABLE_BIT
                };
            }
            if slot.name != NO_NAME_ATOM {
                return slot.name.0;
            }
        }
    }
    symbol_name_id(id).0
}

#[inline]
#[doc(hidden)]
pub fn symbol_name_id(id: SymId) -> NameId {
    ensure_thread_local_cache_epoch_current();
    if let Some(name_id) = thread_local_name_id(id) {
        return name_id;
    }
    let (name_id, cacheable) = {
        let registry = global_symbol_registry().read();
        let cacheable = registry.is_tls_cacheable_id(id);
        (registry.try_name_id(id), cacheable)
    };
    let name_id = match name_id {
        Some(name_id) => name_id,
        None => global_symbol_registry().write().ensure_name_atom(id),
    };
    if cacheable {
        thread_local_record_name_id(id, name_id);
    }
    name_id
}

#[inline]
#[doc(hidden)]
pub fn resolve_name(id: NameId) -> &'static str {
    let registry = global_symbol_registry().read();
    registry.resolve_name(id)
}

#[inline]
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[doc(hidden)]
pub fn resolve_name_lisp_string(id: NameId) -> &'static LispString {
    let registry = global_symbol_registry().read();
    registry.resolve_name_lisp_string(id)
}

#[inline]
#[doc(hidden)]
pub fn canonical_symbol_for_name(id: NameId) -> Option<SymId> {
    ensure_thread_local_cache_epoch_current();
    if let Some(sym_id) = thread_local_canonical_symbol_for_name(id) {
        return Some(sym_id);
    }
    let registry = global_symbol_registry().read();
    let sym_id = registry.canonical_symbol_for_name(id)?;
    drop(registry);
    thread_local_record_canonical_symbol_for_name(id, sym_id);
    Some(sym_id)
}

/// A process-stable UTF-8 spelling of a symbol name whose bytes are not UTF-8.
///
/// The spelling is not the name. Each byte that is not a Unicode scalar
/// becomes U+FFFD. Intern, `symbol-name`, and equality keep the Lisp string.
/// The cache key is that spelling, so two different raw names may share a
/// view; they do not share a symbol.
fn lossy_raw_byte_symbol_name(name: &'static LispString) -> &'static str {
    static CACHE: OnceLock<parking_lot::Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let rendered =
        crate::emacs_char::emacs_bytes_to_lossy_string(name.as_bytes(), name.is_multibyte());
    let cache = CACHE.get_or_init(|| parking_lot::Mutex::new(HashMap::new()));
    let mut guard = cache.lock();
    if let Some(existing) = guard.get(&rendered) {
        return existing;
    }
    let leaked: &'static str = Box::leak(rendered.clone().into_boxed_str());
    guard.insert(rendered, leaked);
    leaked
}

/// Resolve a SymId to a UTF-8 view of its name.
///
/// Valid UTF-8 is returned as those bytes. A raw-byte name has no such view:
/// this returns the lossy spelling from [`lossy_raw_byte_symbol_name`] and
/// does not build a `str` from the raw bytes.
#[inline]
pub fn resolve_sym(id: SymId) -> &'static str {
    ensure_thread_local_cache_epoch_current();
    if let Some(is_canonical) = thread_local_is_canonical(id)
        && is_canonical
        && let Some(s) = thread_local_resolve(id)
    {
        return s;
    }
    let (name_value, is_canonical, cacheable) = {
        let registry = global_symbol_registry().read();
        (
            registry.try_resolve_lisp_string(id),
            registry.is_canonical_id(id),
            registry.is_tls_cacheable_id(id),
        )
    };
    let name_value = match name_value {
        Some(name) => name,
        None => {
            let mut registry = global_symbol_registry().write();
            let atom = registry.ensure_name_atom(id);
            registry.names.resolve_lisp_string(atom)
        }
    };
    if cacheable {
        thread_local_record_canonical(id, is_canonical);
        if is_canonical {
            thread_local_record_name(id, name_value);
        }
    }
    name_value
        .as_utf8_str()
        .unwrap_or_else(|| lossy_raw_byte_symbol_name(name_value))
}

/// Resolve a SymId to its exact Lisp-string name using the global runtime
/// symbol registry.
#[inline]
pub fn resolve_sym_lisp_string(id: SymId) -> &'static LispString {
    ensure_thread_local_cache_epoch_current();
    if let Some(name) = thread_local_resolve_lisp_string(id) {
        return name;
    }
    #[cfg(test)]
    note_resolve_sym_lisp_string_registry_read();
    let (name, cacheable) = {
        let registry = global_symbol_registry().read();
        (
            registry.try_resolve_lisp_string(id),
            registry.is_tls_cacheable_id(id),
        )
    };
    let name = match name {
        Some(name) => name,
        None => {
            let mut registry = global_symbol_registry().write();
            let atom = registry.ensure_name_atom(id);
            registry.names.resolve_lisp_string(atom)
        }
    };
    if cacheable {
        thread_local_record_name(id, name);
    }
    name
}

/// Remove ID from the process-global canonical name map.
///
/// GNU `unintern` unlinks a symbol object from the obarray and marks that
/// object uninterned; a later `intern` of the same name allocates a distinct
/// symbol.  Neomacs keeps symbol objects in a process-global registry, so the
/// obarray layer must explicitly remove the registry's canonical name mapping
/// when the initial obarray uninterns a canonical symbol.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn unintern_canonical_id(id: SymId) -> bool {
    let changed = {
        let mut registry = global_symbol_registry().write();
        let changed = registry.unintern_canonical_symbol(id);
        if changed {
            // Publish invalidation before an uncached reader can observe the
            // removed mapping; cache hits validate this epoch with Acquire.
            symbol_registry_epoch().fetch_add(1, Ordering::AcqRel);
        }
        changed
    };
    if changed {
        ensure_thread_local_cache_epoch_current();
    }
    changed
}

/// The string a symbol's name READS as from Lisp, with the object-vs-atom
/// distinction kept in the type: the name object the symbol was created from
/// when it has one on the current heap, else its process-lifetime name atom.
///
/// GNU has only the first case -- a symbol's name is the string object it was
/// created from -- so everything Lisp can observe follows the object:
/// `symbol-name`, printing, and obarray lookup, including through a later
/// `aset` on that string.
///
/// Do NOT cache the borrow. Unlike the process-lifetime atom from
/// [`resolve_sym_lisp_string`], a name object is an ordinary GC-managed heap
/// string owned by one heap.  DIVERGENCES.md 167: this function used to have a
/// flattened sibling, `resolve_sym_lisp_name`, that answered
/// `&'static LispString` for BOTH cases -- so the sentence directly above was
/// advice a caller could ignore silently.  It is a lifetime now: hold the
/// [`LispVisibleSymbolName`] and take [`LispVisibleSymbolName::text`] at the
/// point of use, exactly as GNU takes `SDATA` only after `s1 = SYMBOL_NAME
/// (s1)`.
#[inline]
#[doc(hidden)]
pub fn resolve_lisp_visible_symbol_name(id: SymId) -> LispVisibleSymbolName {
    let heap_id = crate::tagged::gc::current_tagged_heap_identity().map(SymbolNameHeapId);
    let epoch = SYMBOL_NAME_MATERIALIZATION_EPOCH.load(Ordering::Acquire);
    let cached = VISIBLE_SYMBOL_NAME_CACHE
        .try_with(|cache| {
            let cache = cache.borrow();
            if cache.heap_id != heap_id {
                return None;
            }
            cache.names.get(&id).copied()
        })
        .ok()
        .flatten();
    if let Some(cached) = cached
        && cached.epoch == epoch
    {
        return cached.name;
    }
    resolve_lisp_visible_symbol_name_uncached(id, heap_id)
}

#[derive(Clone, Copy)]
struct VisibleSymbolNameCacheEntry {
    epoch: u64,
    name: LispVisibleSymbolName,
}

// Cache only names read on the current heap, without allocating a dense array
// up to the largest process-global symbol ID. A fixed-slot cache made repeated
// scans larger than its capacity slower by taking the miss path on every read.
// Retain the working set instead, releasing its storage when the heap changes.
// Store typed values, never borrowed heap strings: mutation stays live on hits.
#[derive(Default)]
struct VisibleSymbolNameCache {
    heap_id: Option<SymbolNameHeapId>,
    names: FxHashMap<SymId, VisibleSymbolNameCacheEntry>,
}

thread_local! {
    static VISIBLE_SYMBOL_NAME_CACHE: RefCell<VisibleSymbolNameCache> =
        RefCell::new(VisibleSymbolNameCache::default());
}

// The only transition of an existing (heap, symbol) name is Atom -> LispObject.
// Exact names are installed when a fresh symbol ID is allocated; unintern and
// dump restoration never replace an existing ID's name. Publishing a lazy name
// object invalidates atom views on every thread before releasing the write lock.
// Heap IDs are unique across heap lifetimes. Object views are already rooted by
// the registry's per-heap index and the collector does not move their objects.
static SYMBOL_NAME_MATERIALIZATION_EPOCH: AtomicU64 = AtomicU64::new(0);

#[inline(never)]
fn resolve_lisp_visible_symbol_name_uncached(
    id: SymId,
    heap_id: Option<SymbolNameHeapId>,
) -> LispVisibleSymbolName {
    let (name, cacheable, epoch) = {
        let registry = global_symbol_registry().read();
        let name = registry.try_resolve_lisp_visible_name(id);
        let cacheable = registry.is_tls_cacheable_id(id);
        // Pair the epoch with the resolved view under the same lock. Reading it
        // after unlocking could label an old atom with a newly materialized epoch.
        let epoch = SYMBOL_NAME_MATERIALIZATION_EPOCH.load(Ordering::Acquire);
        (name, cacheable, epoch)
    };
    let (name, cacheable, epoch) = match name {
        Some(name) => (name, cacheable, epoch),
        None => {
            let mut registry = global_symbol_registry().write();
            let name = registry.resolve_or_materialize_lisp_visible_name(id);
            let cacheable = registry.is_tls_cacheable_id(id);
            let epoch = SYMBOL_NAME_MATERIALIZATION_EPOCH.load(Ordering::Acquire);
            (name, cacheable, epoch)
        }
    };
    if cacheable {
        // Diagnostics can resolve names after this cache's thread-local destructor
        // has run. The registry remains available, so caching is optional there.
        let _ = VISIBLE_SYMBOL_NAME_CACHE.try_with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.heap_id != heap_id {
                *cache = VisibleSymbolNameCache {
                    heap_id,
                    names: FxHashMap::default(),
                };
            }
            cache
                .names
                .insert(id, VisibleSymbolNameCacheEntry { epoch, name });
        });
    }
    name
}

/// Return the one Lisp name object for `id` in the current tagged heap.
///
/// GNU stores this object directly in `struct Lisp_Symbol`.  Neomacs keeps
/// process-global symbol identity separate from evaluator-local heaps, so an
/// atom-backed symbol acquires its object lazily and caches it under the typed
/// `(heap, symbol)` identity.  The allocation happens outside the registry
/// lock; the second lookup makes concurrent first reads converge on one
/// published object.
#[doc(hidden)]
pub fn materialize_symbol_name_value(id: SymId) -> TaggedValue {
    let heap_id = SymbolNameHeapId(
        crate::tagged::gc::current_tagged_heap_identity()
            .expect("materializing a Lisp symbol name requires an installed tagged heap"),
    );
    enum MaterializeNameSource {
        Cached(TaggedValue),
        Borrowed(&'static LispString),
        MultibyteAsciiOf(&'static LispString),
        NeedsEnsure,
    }

    let source = {
        let registry = global_symbol_registry().read();
        if let Some(value) = registry.resolve_name_value_in_heap(id, heap_id) {
            MaterializeNameSource::Cached(value)
        } else if let Some(slot) = registry.slot(id) {
            match slot.name_origin {
                SymbolNameOrigin::MultibyteAsciiAtom => MaterializeNameSource::MultibyteAsciiOf(
                    registry.names.resolve_lisp_string(slot.name),
                ),
                SymbolNameOrigin::ReaderAtom => MaterializeNameSource::Borrowed(
                    registry
                        .reader_name_atoms
                        .get(&id)
                        .expect("reader name atom exists")
                        .0,
                ),
                SymbolNameOrigin::AtomOnly
                | SymbolNameOrigin::LispObject
                | SymbolNameOrigin::HeapOnly => match registry.try_resolve_lisp_string(id) {
                    Some(atom) => MaterializeNameSource::Borrowed(atom),
                    None => MaterializeNameSource::NeedsEnsure,
                },
            }
        } else {
            MaterializeNameSource::NeedsEnsure
        }
    };
    let materialized = match source {
        MaterializeNameSource::Cached(value) => return value,
        MaterializeNameSource::Borrowed(atom) => TaggedValue::heap_string(atom.clone()),
        MaterializeNameSource::MultibyteAsciiOf(atom) => {
            let text = std::str::from_utf8(atom.as_bytes()).expect("plain ASCII symbol atom");
            TaggedValue::heap_string(LispString::from_utf8(text))
        }
        MaterializeNameSource::NeedsEnsure => {
            let atom = {
                let mut registry = global_symbol_registry().write();
                if let Some(value) = registry.resolve_name_value_in_heap(id, heap_id) {
                    return value;
                }
                let name_id = registry.ensure_name_atom(id);
                registry.names.resolve_lisp_string(name_id)
            };
            TaggedValue::heap_string(atom.clone())
        }
    };
    let mut registry = global_symbol_registry().write();
    if let Some(value) = registry.resolve_name_value_in_heap(id, heap_id) {
        return value;
    }

    // Another heap reading the name means the symbol left its birth heap,
    // whose collector alone decides reclamation.
    registry.pin_if_foreign(id, heap_id);
    let key = MaterializedSymbolNameKey {
        heap_id,
        symbol: id,
    };
    let old = registry
        .materialized_name_values
        .insert(key, HeapNameWord::of(materialized));
    debug_assert!(
        old.is_none(),
        "materialized symbol name replaced after lookup"
    );
    registry.name_value_roots.insert(SymbolNameValue {
        word: HeapNameWord::of(materialized),
        heap_id,
    });
    if registry.is_tls_cacheable_id(id) {
        SYMBOL_NAME_MATERIALIZATION_EPOCH.fetch_add(1, Ordering::Release);
    }
    materialized
}

/// Map a set of Lisp-visible symbol names under one registry read lock.
///
/// GNU stores the name directly in each symbol, so an obarray scan performs no
/// global lock acquisition per candidate. Keeping the lock inside this batch
/// boundary gives Neomacs the same O(1)-lock scan shape.  The mapper writes
/// directly into the caller's final collection, so no parallel full-obarray
/// name collection is required. `LispVisibleSymbolName` carries either a
/// process-lifetime atom or the exact rooted Lisp value, never a reference into
/// the registry lock.
#[doc(hidden)]
pub fn map_lisp_visible_symbol_names<T>(
    ids: &[SymId],
    mut map: impl FnMut(SymId, LispVisibleSymbolName) -> T,
) -> Vec<T> {
    let mut resolved = Vec::with_capacity(ids.len());
    let mut missing = Vec::new();
    {
        let registry = global_symbol_registry().read();
        for (idx, &id) in ids.iter().enumerate() {
            if let Some(name) = registry.try_resolve_lisp_visible_name(id) {
                resolved.push(Some(name));
            } else {
                resolved.push(None);
                missing.push((idx, id));
            }
        }
    }
    if !missing.is_empty() {
        let mut registry = global_symbol_registry().write();
        for (idx, id) in missing {
            resolved[idx] = Some(registry.resolve_or_materialize_lisp_visible_name(id));
        }
    }
    ids.iter()
        .zip(resolved)
        .map(|(&id, name)| {
            // SAFETY-INVARIANT: every `None` slot was populated in the `missing` loop above.
            let name = match name {
                Some(name) => name,
                None => unreachable!("all symbol names resolved"),
            };
            map(id, name)
        })
        .collect()
}

#[doc(hidden)]
pub fn collect_symbol_name_gc_roots(roots: &mut Vec<TaggedValue>, heap_id: usize) {
    let registry = global_symbol_registry().read();
    registry.collect_name_value_roots(roots, heap_id);
}

// ---------------------------------------------------------------------------
// Thread-local lockless cache for SymId -> &'static str
// ---------------------------------------------------------------------------
//
// `resolve_sym` is called from many bytecode hot paths (e.g. `is_keyword`,
// debug formatting) and acquiring the global RwLock — even with parking_lot
// — is many extra atomic ops per call. Once a SymId is interned, the
// underlying interned `&'static LispString` is permanently valid, so the
// (id -> name) mapping is monotonic and stable for the lifetime of the process.

#[derive(Clone, Copy, Debug)]
struct SymbolCacheEntry {
    /// A thin pointer is enough here. Converting the interned `LispString` to
    /// `&str` on a hit avoids paying for a 16-byte fat pointer in every dense
    /// cache entry.
    name: Option<&'static LispString>,
    /// `Some(true)` only after `as_utf8_str` accepted `name`. The hit path
    /// then rebuilds `&str` without scanning. `Some(false)` is a raw-byte
    /// name: `thread_local_resolve` misses and `resolve_sym` returns the
    /// lossy spelling instead of these bytes.
    utf8: Option<bool>,
    /// `NameId(u32::MAX)` is reserved globally and doubles as the cache-miss
    /// sentinel, avoiding the padding of `Option<NameId>`.
    name_id: u32,
    canonical: Option<bool>,
    keyword: Option<bool>,
}

impl Default for SymbolCacheEntry {
    fn default() -> Self {
        Self {
            name: None,
            utf8: None,
            name_id: SYMBOL_NAME_CACHE_MISSING,
            canonical: None,
            keyword: None,
        }
    }
}

const SYMBOL_NAME_CACHE_MISSING: u32 = u32::MAX;
// Canonical `nil` has SymId 0. Leaving its name-cache slot at zero merely
// makes that one lookup miss the cache; every other canonical SymId can be
// stored directly, which keeps this dense NameId-indexed table at four bytes
// per entry instead of eight for `Option<SymId>`.
const NAME_CANONICAL_CACHE_MISSING: u32 = NIL_SYM_ID.0;

thread_local! {
    // Cell, not RefCell: read on EVERY cached symbol query (epoch check),
    // and a u64 needs no borrow flag.
    static THREAD_CACHE_EPOCH: Cell<u64> = const { Cell::new(0) };
    static INTERN_STR_CACHE: RefCell<HashMap<&'static str, SymId, FxBuildHasher>> =
        RefCell::new(HashMap::with_hasher(FxBuildHasher));
    static SYMBOL_CACHE: RefCell<Vec<SymbolCacheEntry>> = const { RefCell::new(Vec::new()) };
    static NAME_CANONICAL_SYMBOL_CACHE: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static RESOLVE_SYM_LISP_STRING_REGISTRY_READS: RefCell<usize> = const { RefCell::new(0) };
    pub(crate) static INTERN_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static INTERN_CALL_NAMES: RefCell<Vec<String>> =
        const { RefCell::new(Vec::new()) };
    static EXACT_SYMBOL_NAME_VALUE_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MATERIALIZED_SYMBOL_NAME_VALUE_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
fn note_exact_symbol_name_value_probe() {
    EXACT_SYMBOL_NAME_VALUE_PROBES.set(EXACT_SYMBOL_NAME_VALUE_PROBES.get() + 1);
}

#[cfg(not(any(test, feature = "test-support")))]
fn note_exact_symbol_name_value_probe() {}

#[cfg(any(test, feature = "test-support"))]
fn note_materialized_symbol_name_value_probe() {
    MATERIALIZED_SYMBOL_NAME_VALUE_PROBES.set(MATERIALIZED_SYMBOL_NAME_VALUE_PROBES.get() + 1);
}

#[cfg(not(any(test, feature = "test-support")))]
fn note_materialized_symbol_name_value_probe() {}

#[cfg(test)]
#[cfg(test)]
fn reset_symbol_name_value_probes() {
    EXACT_SYMBOL_NAME_VALUE_PROBES.set(0);
    MATERIALIZED_SYMBOL_NAME_VALUE_PROBES.set(0);
}

#[cfg(test)]
fn symbol_name_value_probes() -> (usize, usize) {
    (
        EXACT_SYMBOL_NAME_VALUE_PROBES.get(),
        MATERIALIZED_SYMBOL_NAME_VALUE_PROBES.get(),
    )
}

#[cfg(test)]
fn note_resolve_sym_lisp_string_registry_read() {
    RESOLVE_SYM_LISP_STRING_REGISTRY_READS.with(|reads| *reads.borrow_mut() += 1);
}

#[cfg(test)]
pub(crate) fn reset_resolve_sym_lisp_string_registry_reads() {
    RESOLVE_SYM_LISP_STRING_REGISTRY_READS.with(|reads| *reads.borrow_mut() = 0);
}

#[cfg(test)]
pub(crate) fn resolve_sym_lisp_string_registry_reads() -> usize {
    RESOLVE_SYM_LISP_STRING_REGISTRY_READS.with(|reads| *reads.borrow())
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn reset_intern_calls() {
    INTERN_CALLS.set(0);
    INTERN_CALL_NAMES.with(|names| names.borrow_mut().clear());
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn intern_calls() -> usize {
    INTERN_CALLS.get()
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn intern_call_names() -> Vec<String> {
    INTERN_CALL_NAMES.with(|names| names.borrow().clone())
}

fn ensure_thread_local_cache_epoch_current() {
    let current = symbol_registry_epoch().load(Ordering::Acquire);
    THREAD_CACHE_EPOCH.with(|epoch| {
        if epoch.get() == current {
            return;
        }
        epoch.set(current);
        INTERN_STR_CACHE.with(|cache| cache.borrow_mut().clear());
        SYMBOL_CACHE.with(|cache| cache.borrow_mut().clear());
        NAME_CANONICAL_SYMBOL_CACHE.with(|cache| cache.borrow_mut().clear());
    });
}

/// Extra `SymId` slots reserved beyond the current interner span.
///
/// Reserve-only headroom: the measured many-threads jobs allocate zero new
/// symbol ids after owner creation, so this is defensive for callers that do
/// intern during a job, not a measured requirement. One eighth of the span
/// keeps the reservation below the doubling capacity the natural growth path
/// would end at (2x), which is what the reservation is saving.
const SYMBOL_CACHE_HEADROOM_DIVISOR: usize = 8;

/// The capacity [`prepare_thread_symbol_caches`] reserves for `SYMBOL_CACHE`.
fn symbol_cache_target(span: usize) -> usize {
    span.saturating_add(span / SYMBOL_CACHE_HEADROOM_DIVISOR)
}

/// Reserve the per-OS-thread dense `SymId` cache for a fresh Green owner.
///
/// A fresh Green owner runs on a fresh OS thread, whose symbol cache starts
/// empty and is then rebuilt through `resize` growth as the owner touches
/// ordinary symbols: the first touches allocate, the next higher id reallocates
/// and copies the prefix, and the natural doubling can end at twice the span.
/// Callers invoke this once on the cold owner-creation path so one allocation
/// up front covers the ids the owner will touch.
///
/// Reserve-only: `thread_local_record_name`, `_name_id`, `_canonical` and
/// `_keyword` keep `resize(idx + 1)` as the fill and as the fallback when the
/// interner grows past the reservation; the epoch reset above clears without
/// dropping capacity.
///
/// The `NameId`-indexed `NAME_CANONICAL_SYMBOL_CACHE` is not reserved: the
/// measured many-threads jobs never touch it (its length stayed zero while its
/// full name span would have been allocated per worker), so its first use
/// grows it lazily. The sparse name-keyed `INTERN_STR_CACHE` is likewise left
/// to its lazy growth: its size follows the distinct spellings an owner
/// interns, not the `SymId` span.
#[doc(hidden)]
pub fn prepare_thread_symbol_caches() {
    let symbol_span = global_symbol_registry().read().symbol_span();
    let target = symbol_cache_target(symbol_span);
    SYMBOL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let len = cache.len();
        if cache.capacity() < target {
            cache.reserve_exact(target - len);
        }
    });
}

/// A paired spelling/hash query for the private native positive cache.
///
/// `&str` supplies only the ordinary UTF-8 domain. Supplied-count Lisp names
/// keep their separate registry APIs; cache admission already proves the
/// canonical atom's bytes and computed character count. Hash exactly as a
/// stored `&'static str`, not as its byte slice.
#[derive(Debug)]
struct NativeCacheQuery<'a> {
    name: &'a str,
    hash: u64,
}

impl<'a> From<&'a str> for NativeCacheQuery<'a> {
    #[inline(always)]
    fn from(name: &'a str) -> Self {
        Self {
            name,
            hash: FxBuildHasher.hash_one(name),
        }
    }
}

// Preserve the cache hit inside both ordinary intern and reader lookup;
// outlining this small helper adds a call for every name probe.
#[inline(always)]
fn thread_local_interned_str(s: &str) -> Option<SymId> {
    let query = NativeCacheQuery::from(s);
    match INTERN_STR_CACHE.try_with(|cache| {
        cache
            .borrow()
            .raw_entry()
            .from_hash(query.hash, |candidate| *candidate == query.name)
            .map(|(_, id)| *id)
    }) {
        Ok(sym_id) => sym_id,
        Err(error) => panic_intern_str_cache_access(error),
    }
}

// Match LocalKey::with's destruction failure while keeping its cold panic
// separate from the positive-cache lookup. The installed try_with API carries
// an inline hint; this wrapper is inlined at each existing lookup call site.
#[cold]
#[inline(never)]
#[track_caller]
fn panic_intern_str_cache_access(error: std::thread::AccessError) -> ! {
    panic!("cannot access a Thread Local Storage value during or after destruction: {error:?}")
}

#[inline]
fn thread_local_record_interned_str(s: &'static str, id: SymId) {
    INTERN_STR_CACHE.with(|cache| {
        cache.borrow_mut().insert(s, id);
    });
}

#[inline]
fn thread_local_resolve(id: SymId) -> Option<&'static str> {
    // Record time stores whether the interned bytes are UTF-8. A hit then
    // rebuilds `&str` with no scan. A raw-byte name is `Some(false)` and
    // misses, so `resolve_sym` takes the slow path and returns the lossy
    // spelling. The raw bytes are never a `str`.
    let name = SYMBOL_CACHE.with(|cache| {
        let cache = cache.borrow();
        let entry = cache.get(id.0 as usize)?;
        match (entry.name, entry.utf8) {
            (Some(name), Some(true)) => Some(name),
            _ => None,
        }
    })?;
    // SAFETY: `utf8` is `Some(true)` only after `LispString::as_utf8_str`
    // accepted these bytes. An interned name is immutable for the process
    // lifetime, so the scan is not repeated on the hit path.
    Some(unsafe { std::str::from_utf8_unchecked(name.as_bytes()) })
}

/// A symbol name this thread has already classified.
///
/// `Utf8` was accepted by `as_utf8_str` at record time. `Raw` is a name that
/// is not UTF-8. Neither arm scans the bytes again.
#[derive(Clone, Copy)]
pub(crate) enum RecordedSymbolName {
    Utf8(&'static str),
    Raw(&'static [u8]),
}

/// The recorded name, if this thread has classified `id`.
///
/// A hit does not call `from_utf8` and does not read the symbol registry.
#[inline]
pub(crate) fn recorded_symbol_name(id: SymId) -> Option<RecordedSymbolName> {
    ensure_thread_local_cache_epoch_current();
    if let Some(text) = thread_local_resolve(id) {
        return Some(RecordedSymbolName::Utf8(text));
    }
    thread_local_recorded_raw_name(id).map(|name| RecordedSymbolName::Raw(name.as_bytes()))
}

#[inline]
fn thread_local_recorded_raw_name(id: SymId) -> Option<&'static LispString> {
    SYMBOL_CACHE.with(|cache| {
        let cache = cache.borrow();
        let entry = cache.get(id.0 as usize)?;
        match (entry.name, entry.utf8) {
            (Some(name), Some(false)) => Some(name),
            _ => None,
        }
    })
}

#[inline]
fn thread_local_resolve_lisp_string(id: SymId) -> Option<&'static LispString> {
    SYMBOL_CACHE.with(|cache| {
        let cache = cache.borrow();
        cache.get(id.0 as usize).and_then(|entry| entry.name)
    })
}

#[inline]
fn thread_local_record_name(id: SymId, name: &'static LispString) {
    let utf8 = name.as_utf8_str().is_some();
    SYMBOL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let idx = id.0 as usize;
        if cache.len() <= idx {
            cache.resize(idx + 1, SymbolCacheEntry::default());
        }
        cache[idx].name = Some(name);
        cache[idx].utf8 = Some(utf8);
    });
}

#[inline]
fn thread_local_name_id(id: SymId) -> Option<NameId> {
    SYMBOL_CACHE.with(|cache| {
        let cache = cache.borrow();
        cache
            .get(id.0 as usize)
            .map(|entry| entry.name_id)
            .filter(|&name_id| name_id != SYMBOL_NAME_CACHE_MISSING)
            .map(NameId)
    })
}

#[inline]
fn thread_local_record_name_id(id: SymId, name_id: NameId) {
    debug_assert_ne!(name_id.0, SYMBOL_NAME_CACHE_MISSING);
    SYMBOL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let idx = id.0 as usize;
        if cache.len() <= idx {
            cache.resize(idx + 1, SymbolCacheEntry::default());
        }
        cache[idx].name_id = name_id.0;
    });
}

#[inline]
fn thread_local_is_canonical(id: SymId) -> Option<bool> {
    SYMBOL_CACHE.with(|cache| {
        let cache = cache.borrow();
        cache.get(id.0 as usize).and_then(|entry| entry.canonical)
    })
}

#[inline]
fn thread_local_record_canonical(id: SymId, is_canonical: bool) {
    SYMBOL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let idx = id.0 as usize;
        if cache.len() <= idx {
            cache.resize(idx + 1, SymbolCacheEntry::default());
        }
        cache[idx].canonical = Some(is_canonical);
    });
}

#[inline]
fn thread_local_canonical_symbol_for_name(id: NameId) -> Option<SymId> {
    NAME_CANONICAL_SYMBOL_CACHE.with(|cache| {
        let cache = cache.borrow();
        cache
            .get(id.0 as usize)
            .copied()
            .filter(|&sym_id| sym_id != NAME_CANONICAL_CACHE_MISSING)
            .map(SymId)
    })
}

#[inline]
fn thread_local_record_canonical_symbol_for_name(id: NameId, sym_id: SymId) {
    NAME_CANONICAL_SYMBOL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let idx = id.0 as usize;
        if cache.len() <= idx {
            cache.resize(idx + 1, NAME_CANONICAL_CACHE_MISSING);
        }
        cache[idx] = sym_id.0;
    });
}

#[inline]
fn thread_local_keyword(id: SymId) -> Option<bool> {
    SYMBOL_CACHE.with(|cache| {
        let cache = cache.borrow();
        cache.get(id.0 as usize).and_then(|entry| entry.keyword)
    })
}

#[inline]
fn thread_local_record_keyword(id: SymId, is_keyword: bool) {
    SYMBOL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let idx = id.0 as usize;
        if cache.len() <= idx {
            cache.resize(idx + 1, SymbolCacheEntry::default());
        }
        cache[idx].keyword = Some(is_keyword);
    });
}

#[cfg(test)]
#[path = "tests/intern_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/canonical_publication_guard.rs"]
mod canonical_publication_guard;

#[cfg(test)]
#[path = "tests/seed_prefix_test.rs"]
mod seed_prefix_tests;

#[cfg(test)]
#[path = "tests/declared_name_identity.rs"]
mod declared_name_identity_tests;

#[cfg(test)]
#[path = "tests/native_lookup_cache.rs"]
mod native_lookup_cache_tests;

#[cfg(test)]
#[path = "tests/ascii_reader_name.rs"]
mod ascii_reader_name_tests;

#[cfg(all(test, feature = "test-support"))]
#[path = "tests/boot_extra_citation_drift.rs"]
mod boot_extra_citation_drift_tests;

/// Carrier park: drop the heap-keyed visible symbol-name cache. The intern
/// epoch caches are carrier-intrinsic and keep their capacity.
#[doc(hidden)]
pub fn reset_carrier_tls() {
    VISIBLE_SYMBOL_NAME_CACHE.with(|cache| {
        *cache.borrow_mut() = VisibleSymbolNameCache::default();
    });
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    crate::tls_fingerprint::mix(
        h,
        VISIBLE_SYMBOL_NAME_CACHE.with(|c| {
            let c = c.borrow();
            ((c.heap_id.is_some() as u64) << 32) ^ (c.names.len() as u64)
        }),
    );
}

impl NameId {
    /// Raw construction for re-homed ownership tests (A1 test-support row).
    #[cfg(any(test, feature = "test-support"))]
    pub const fn for_test(raw: u32) -> Self {
        Self(raw)
    }

    #[inline]
    #[doc(hidden)]
    pub fn to_raw(&self) -> u32 {
        self.0
    }
}

/// A1 test-support facade for re-homed ownership tests: names the private
/// name-atom storage without changing product visibility.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::NameAtomStorage as InnerNameAtomStorage;
    use crate::heap_types::LispString;
    use std::borrow::Borrow;
    use std::hash::{Hash, Hasher};

    /// Public handle over one frozen, process-lifetime name atom.
    #[derive(Clone, Copy, Debug)]
    pub struct NameAtomRef(&'static LispString);

    // SAFETY: the same invariant as the private atom: the string is leaked,
    // frozen, property-free and never mutated after publication.
    unsafe impl Send for NameAtomRef {}
    // SAFETY: concurrent reads of the frozen string are safe.
    unsafe impl Sync for NameAtomRef {}

    impl Borrow<LispString> for NameAtomRef {
        fn borrow(&self) -> &LispString {
            self.0
        }
    }

    impl PartialEq for NameAtomRef {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }
    impl Eq for NameAtomRef {}
    impl Hash for NameAtomRef {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.0.hash(state);
        }
    }

    /// Public wrapper over the private process-lifetime name-atom storage.
    pub struct NameAtomStorage(InnerNameAtomStorage);

    impl NameAtomStorage {
        pub fn new() -> Self {
            Self(InnerNameAtomStorage::new())
        }
        /// Freeze NAME and return its process-lifetime atom handle.
        pub fn push(&mut self, name: LispString) -> NameAtomRef {
            NameAtomRef(self.0.push(name).0)
        }
    }

    impl Default for NameAtomStorage {
        fn default() -> Self {
            Self::new()
        }
    }
}

#[cfg(test)]
pub(crate) mod b13_test_hooks {
    use super::*;
    pub(crate) fn resolve_sym_name_value(id: SymId) -> Option<TaggedValue> {
        let registry = global_symbol_registry().read();
        registry.resolve_name_value(id)
    }
}
