//! Miscellaneous commonly-needed builtins.
//!
//! Contains:
//! - Special forms: prog2, save-current-buffer
//! - Pure builtins: copy-alist, rassoc, rassq, assoc-default, make-list, safe-length,
//!   subst-char-in-string, string/char encoding stubs, locale-info
//! - Eval-dependent builtins: backtrace-* helpers, recursion-depth

use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_args, expect_max_args, expect_min_args};
use neovm_value::value::*;
// The unibyte/multibyte conversion subrs moved below the evaluator with
// the stage-3 split (C12); `crate::emacs_core::misc::<name>` keeps working.
#[doc(hidden)]
pub use neovm_value::strings_core::{
    builtin_string_as_multibyte, builtin_string_as_unibyte, builtin_string_to_multibyte,
};
use strum::{EnumString, IntoStaticStr};

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
const MAX_EMACS_CHAR: i64 = 0x3FFFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum LocaleInfoItem {
    Codeset,
    Days,
    Months,
    Paper,
}

impl LocaleInfoItem {
    #[doc(hidden)]
    pub fn from_value(value: Value) -> Option<Self> {
        value.as_bare_symbol_name()?.parse().ok()
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn symbol_name(self) -> &'static str {
        self.into()
    }
}

// ---------------------------------------------------------------------------
// Argument helpers (local to this module)
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub fn expect_wholenump(val: &Value) -> Result<i64, Flow> {
    match val.kind() {
        ValueKind::Fixnum(n) if n >= 0 => Ok(n),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), *val],
        )),
    }
}

/// GNU `CHECK_FIXNUM` (`src/lisp.h`): a fixnum of ANY sign, and `fixnump` --
/// not `wholenump` -- is the predicate the signal names.
///
/// `Fbacktrace_debug` checks LEVEL twice and the two checks disagree:
/// `CHECK_FIXNUM (level)` first (`src/eval.c:4022`), then `CHECK_FIXNAT
/// (nframes)` inside `get_backtrace_frame` (`src/eval.c:3987`).  So GNU
/// answers `(wrong-type-argument fixnump "x")` for a string and
/// `(wrong-type-argument wholenump -1)` for a negative fixnum, and a single
/// `wholenump` check cannot produce both.
fn expect_fixnum(val: &Value) -> Result<i64, Flow> {
    match val.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("fixnump"), *val],
        )),
    }
}

#[doc(hidden)]
pub fn expect_character_code(val: &Value) -> Result<i64, Flow> {
    match val.kind() {
        ValueKind::Fixnum(c) if (0..=0x3F_FFFF).contains(&c) => Ok(c),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), *val],
        )),
    }
}

// ===========================================================================
// Special forms
// ===========================================================================

// ===========================================================================
// Pure builtins (no eval needed)
// ===========================================================================

/// `(copy-alist ALIST)` -- shallow copy an association list.
/// Each top-level cons is copied; the car/cdr of each entry are shared.
#[doc(hidden)]
pub fn builtin_copy_alist(args: Vec<Value>) -> EvalResult {
    expect_args("copy-alist", &args, 1)?;
    let alist = &args[0];
    if !alist.is_nil() && !alist.is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), *alist],
        ));
    }

    let copy = super::builtins::builtin_copy_sequence(vec![*alist])?;
    let mut cursor = copy;
    while cursor.is_cons() {
        let element = cursor.cons_car();
        if element.is_cons() {
            cursor.set_car(Value::cons(element.cons_car(), element.cons_cdr()));
        }
        cursor = cursor.cons_cdr();
    }
    Ok(copy)
}

/// `(rassoc KEY ALIST)` -- find the first entry in ALIST whose cdr equals KEY
/// (using `equal`).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_rassoc(args: Vec<Value>) -> EvalResult {
    builtin_rassoc_with_symbols(args, false)
}

#[doc(hidden)]
pub fn builtin_rassoc_with_ctx(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_rassoc_with_symbols(args, eval.symbols_with_pos_enabled)
}

fn builtin_rassoc_with_symbols(args: Vec<Value>, symbols_with_pos_enabled: bool) -> EvalResult {
    expect_args("rassoc", &args, 2)?;
    let key = args[0];
    let alist = args[1];
    // GNU fns.c:2062: symbols and fixnums can use the eq scan.
    if key.is_nil() || key.is_bare_symbol() || key.is_symbol_with_pos() || key.is_fixnum() {
        return builtin_rassq_values(key, alist, symbols_with_pos_enabled);
    }
    let mut cursor = alist;
    let mut cycle = crate::emacs_core::builtins::GnuTailCycle::new(alist);
    while cursor.is_cons() {
        let pair = cursor.cons_car();
        if pair.is_cons()
            && neovm_value::value::try_equal_value_swp(
                &pair.cons_cdr(),
                &key,
                0,
                symbols_with_pos_enabled,
            )?
        {
            return Ok(pair);
        }
        cursor = cursor.cons_cdr();
        cycle.check(cursor)?;
    }
    if cursor.is_nil() {
        Ok(Value::NIL)
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), alist],
        ))
    }
}

/// Only no-callback scans may retain this thread's capture state across
/// iterations. Captures on other mutator threads do not observe our reads.
#[inline]
fn unobserved_rassq_scan() -> bool {
    !neovm_value::tagged::collection_reads::reads_need_observation()
}

#[inline(always)]
fn rassq_car<const OBSERVED: bool>(value: Value) -> Value {
    if OBSERVED {
        value.cons_car()
    } else {
        value.cons_car_unobserved()
    }
}

#[inline(always)]
fn rassq_cdr<const OBSERVED: bool>(value: Value) -> Value {
    if OBSERVED {
        value.cons_cdr()
    } else {
        value.cons_cdr_unobserved()
    }
}

/// `(rassq KEY ALIST)` -- like rassoc but uses `eq` for comparison.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_rassq(args: Vec<Value>) -> EvalResult {
    builtin_rassq_with_symbols(args, false)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn builtin_rassq_with_symbols(args: Vec<Value>, symbols_with_pos_enabled: bool) -> EvalResult {
    expect_args("rassq", &args, 2)?;
    builtin_rassq_values(args[0], args[1], symbols_with_pos_enabled)
}

#[doc(hidden)]
pub fn builtin_rassq_2(eval: &mut super::eval::Context, key: Value, alist: Value) -> EvalResult {
    builtin_rassq_values(key, alist, eval.symbols_with_pos_enabled)
}

/// `rassq`, scanned like `memq`: no cycle bookkeeping until the budget runs
/// out, then the exact algorithm from the head.
pub(crate) fn builtin_rassq_values(
    key: Value,
    alist: Value,
    symbols_with_pos_enabled: bool,
) -> EvalResult {
    if unobserved_rassq_scan() {
        builtin_rassq_values_scan::<false>(key, alist, symbols_with_pos_enabled)
    } else {
        builtin_rassq_values_observed(key, alist, symbols_with_pos_enabled)
    }
}

// The observed scan's recorder calls must not force register saves in the
// unobserved public entry.
#[cold]
#[inline(never)]
fn builtin_rassq_values_observed(
    key: Value,
    alist: Value,
    symbols_with_pos_enabled: bool,
) -> EvalResult {
    builtin_rassq_values_scan::<true>(key, alist, symbols_with_pos_enabled)
}

#[inline]
fn builtin_rassq_values_scan<const OBSERVED: bool>(
    key: Value,
    alist: Value,
    symbols_with_pos_enabled: bool,
) -> EvalResult {
    if symbols_with_pos_enabled {
        return builtin_rassq_values_swp_scan::<OBSERVED>(key, alist);
    }
    let key_bits = key.bits();
    let mut tail = alist;
    let mut budget = crate::emacs_core::builtins::LIST_SCAN_BUDGET;
    while budget != 0 {
        if !tail.is_cons() {
            if tail.is_nil() {
                return Ok(Value::NIL);
            }
            break;
        }
        let pair = rassq_car::<OBSERVED>(tail);
        if pair.is_cons() && rassq_cdr::<OBSERVED>(pair).bits() == key_bits {
            return Ok(pair);
        }
        tail = rassq_cdr::<OBSERVED>(tail);
        budget -= 1;
    }
    rassq_exact(key, alist)
}

/// [`builtin_rassq_values`]'s exact algorithm, from the head.
#[cold]
#[inline(never)]
fn rassq_exact(key: Value, alist: Value) -> EvalResult {
    let key_bits = key.bits();
    let mut tail = alist;
    let mut cycle = crate::emacs_core::builtins::GnuTailCycle::new(alist);

    while tail.is_cons() {
        let pair_car = tail.cons_car();
        if pair_car.is_cons() && pair_car.cons_cdr().bits() == key_bits {
            return Ok(pair_car);
        }

        tail = tail.cons_cdr();
        cycle.check(tail)?;
    }

    if tail.is_nil() {
        Ok(Value::NIL)
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), alist],
        ))
    }
}

fn builtin_rassq_values_swp_scan<const OBSERVED: bool>(key: Value, alist: Value) -> EvalResult {
    let bare = crate::emacs_core::builtins::positioned_symbol_scan::<OBSERVED>(key).unwrap_or(key);
    if !bare.is_bare_symbol() {
        return builtin_rassq_values_scan::<OBSERVED>(key, alist, false);
    }
    let mut tail = alist;
    let mut budget = crate::emacs_core::builtins::LIST_SCAN_BUDGET;
    while budget != 0 {
        if !tail.is_cons() {
            if tail.is_nil() {
                return Ok(Value::NIL);
            }
            break;
        }
        let pair = rassq_car::<OBSERVED>(tail);
        if pair.is_cons()
            && crate::emacs_core::builtins::eq_bare_symbol_swp_scan::<OBSERVED>(
                rassq_cdr::<OBSERVED>(pair),
                bare,
            )
        {
            return Ok(pair);
        }
        tail = rassq_cdr::<OBSERVED>(tail);
        budget -= 1;
    }
    rassq_swp_exact(bare, alist)
}

/// [`builtin_rassq_values_swp_scan`]'s exact algorithm, from the head.
#[cold]
#[inline(never)]
fn rassq_swp_exact(bare: Value, alist: Value) -> EvalResult {
    let mut tail = alist;
    let mut cycle = crate::emacs_core::builtins::GnuTailCycle::new(alist);

    while tail.is_cons() {
        let pair_car = tail.cons_car();
        if pair_car.is_cons()
            && crate::emacs_core::builtins::eq_bare_symbol_swp(pair_car.cons_cdr(), bare)
        {
            return Ok(pair_car);
        }

        tail = tail.cons_cdr();
        cycle.check(tail)?;
    }

    if tail.is_nil() {
        Ok(Value::NIL)
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), alist],
        ))
    }
}

#[cfg(test)]
pub(crate) fn rassq_exact_for_test(key: Value, alist: Value, swp: bool) -> EvalResult {
    let bare = key.as_symbol_with_pos_sym().unwrap_or(key);
    if swp && bare.is_bare_symbol() {
        rassq_swp_exact(bare, alist)
    } else {
        rassq_exact(key, alist)
    }
}

/// `(make-list LENGTH INIT)` -- create a list of LENGTH elements, each INIT.
#[doc(hidden)]
pub fn builtin_make_list(args: Vec<Value>) -> EvalResult {
    expect_args("make-list", &args, 2)?;
    let length = expect_wholenump(&args[0])?;
    let init = &args[1];
    let items: Vec<Value> = (0..length as usize).map(|_| *init).collect();
    Ok(Value::list(items))
}

/// `(string-repeat STRING COUNT)` -- repeat STRING COUNT times.
#[cfg(test)]
pub(crate) fn builtin_string_repeat(args: Vec<Value>) -> EvalResult {
    expect_args("string-repeat", &args, 2)?;
    let ls = args[0].as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )
    })?;
    let count = expect_wholenump(&args[1])? as usize;
    // Issue #131: repeat the real Emacs bytes so raw-unibyte content round-trips,
    // instead of the PUA-sentinel storage string.
    let mut bytes = Vec::with_capacity(ls.as_bytes().len() * count);
    for _ in 0..count {
        bytes.extend_from_slice(ls.as_bytes());
    }
    let repeated = if ls.is_multibyte() {
        neovm_value::heap_types::LispString::from_emacs_bytes(bytes)
    } else {
        neovm_value::heap_types::LispString::from_unibyte(bytes)
    };
    Ok(Value::heap_string(repeated))
}

/// `(safe-length LIST)` -- return the length of LIST without signaling.
#[doc(hidden)]
pub fn builtin_safe_length(args: Vec<Value>) -> EvalResult {
    expect_args("safe-length", &args, 1)?;
    let mut tail = args[0];
    let mut length: i64 = 0;
    let mut tortoise = tail;
    let mut max: i64 = 2;
    let mut n: i64 = 0;
    let mut q: u16 = 2;

    while tail.is_cons() {
        length += 1;
        tail = tail.cons_cdr();

        q = q.wrapping_sub(1);
        let check_cycle = if q != 0 {
            true
        } else {
            n -= 1;
            if n > 0 {
                true
            } else {
                max <<= 1;
                n = max >> u16::BITS;
                q = max as u16;
                tortoise = tail;
                false
            }
        };

        if check_cycle && eq_value(&tail, &tortoise) {
            break;
        }
    }

    Ok(Value::fixnum(length))
}

/// `(subst-char-in-string FROMCHAR TOCHAR STRING &optional INPLACE)` --
/// replace all occurrences of FROMCHAR with TOCHAR in STRING.
/// INPLACE is ignored (we always return a new string).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_subst_char_in_string(args: Vec<Value>) -> EvalResult {
    expect_min_args("subst-char-in-string", &args, 3)?;
    expect_max_args("subst-char-in-string", &args, 4)?;
    let from_code = expect_character_code(&args[0])? as u32;
    let to_code = expect_character_code(&args[1])? as u32;
    let src_ls = args[2].as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[2]],
        )
    })?;

    use neovm_value::emacs_char;
    let src_bytes = src_ls.as_bytes();

    // Unibyte path: each byte is one character. If either FROM or TO
    // doesn't fit in a single byte the substitution can't apply, so
    // return the original string unchanged (mirroring GNU which only
    // allows unibyte chars in unibyte contexts).
    if !src_ls.is_multibyte() {
        if from_code > 0xFF || to_code > 0xFF {
            return Ok(args[2]);
        }
        let from_byte = from_code as u8;
        if !src_bytes.contains(&from_byte) {
            return Ok(args[2]);
        }
        let to_byte = to_code as u8;
        let replaced: Vec<u8> = src_bytes
            .iter()
            .map(|&b| if b == from_byte { to_byte } else { b })
            .collect();
        return Ok(Value::heap_string(
            neovm_value::heap_types::LispString::from_unibyte(replaced),
        ));
    }

    // Multibyte path: walk FROM via emacs_char::string_char, emitting
    // TO's Emacs encoding whenever the decoded char matches FROM.
    // Unlike the old same-length-only helper, this handles FROM/TO pairs
    // that encode to different byte counts (matching GNU fns.c:3196).
    let mut to_buf = [0u8; emacs_char::MAX_MULTIBYTE_LENGTH];
    let to_len = emacs_char::char_string(to_code, &mut to_buf);
    let to_bytes = &to_buf[..to_len];

    let mut out = Vec::with_capacity(src_bytes.len());
    let mut changed = false;
    let mut pos = 0;
    while pos < src_bytes.len() {
        let (code, len) = emacs_char::string_char(&src_bytes[pos..]);
        let clen = len.max(1);
        if code.code() == from_code {
            out.extend_from_slice(to_bytes);
            changed = true;
        } else {
            out.extend_from_slice(&src_bytes[pos..pos + clen]);
        }
        pos += clen;
    }
    if !changed {
        return Ok(args[2]);
    }
    Ok(Value::heap_string(
        neovm_value::heap_types::LispString::from_emacs_bytes(out),
    ))
}

/// `(string-to-unibyte STRING)` -- convert to unibyte storage.
#[doc(hidden)]
pub fn builtin_string_to_unibyte(args: Vec<Value>) -> EvalResult {
    use neovm_value::emacs_char;
    expect_args("string-to-unibyte", &args, 1)?;
    let ls = args[0].as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )
    })?;
    if !ls.is_multibyte() {
        return Ok(args[0]);
    }
    let src = ls.as_bytes();
    let mut bytes = Vec::with_capacity(ls.schars());
    let mut pos = 0;
    let mut idx = 0usize;
    while pos < src.len() {
        let (cp, len) = emacs_char::string_char(&src[pos..]);
        pos += len;
        if cp.code() <= 0x7F {
            bytes.push(cp.code() as u8);
        } else if emacs_char::char_byte8_p(cp.code()) {
            bytes.push(emacs_char::char_to_byte8(cp.code()));
        } else {
            return Err(signal(
                "error",
                vec![Value::string(format!(
                    "Cannot convert character at index {idx} to unibyte"
                ))],
            ));
        }
        idx += 1;
    }
    Ok(Value::heap_string(
        neovm_value::heap_types::LispString::from_unibyte(bytes),
    ))
}

/// `(unibyte-char-to-multibyte CHAR)` -- map 0..255 to multibyte/raw-byte char code.
#[doc(hidden)]
pub fn builtin_unibyte_char_to_multibyte(args: Vec<Value>) -> EvalResult {
    expect_args("unibyte-char-to-multibyte", &args, 1)?;
    let code = expect_character_code(&args[0])?;
    if code > 0xFF {
        return Err(signal(
            "error",
            vec![Value::string(format!("Not a unibyte character: {code}"))],
        ));
    }
    if code < 0x80 {
        Ok(Value::fixnum(code))
    } else {
        Ok(Value::fixnum(code + 0x3FFF00))
    }
}

/// `(multibyte-char-to-unibyte CHAR)` -- map multibyte/raw-byte char code to byte.
///
/// Mirrors GNU `Fmultibyte_char_to_unibyte` in `character.c`: characters
/// below 256 are passed through (latin1/unibyte ambiguity), eight-bit
/// raw-byte chars decode to their byte via `CHAR_TO_BYTE_SAFE`, and
/// anything else returns -1.
#[doc(hidden)]
pub fn builtin_multibyte_char_to_unibyte(args: Vec<Value>) -> EvalResult {
    expect_args("multibyte-char-to-unibyte", &args, 1)?;
    let code = expect_character_code(&args[0])?;
    if code < 256 {
        // Can't distinguish a byte read from a unibyte buffer from a
        // latin1 char, so let it slide.
        return Ok(Value::fixnum(code));
    }
    Ok(Value::fixnum(
        match neovm_value::emacs_char::char_to_byte_safe(code as u32) {
            Some(b) => b as i64,
            None => -1,
        },
    ))
}

/// `(locale-info ITEM)` -- minimal locale info.
/// Returns a small oracle-aligned subset in batch mode.
#[doc(hidden)]
pub fn builtin_locale_info(args: Vec<Value>) -> EvalResult {
    expect_args("locale-info", &args, 1)?;
    match LocaleInfoItem::from_value(args[0]) {
        Some(LocaleInfoItem::Codeset) => Ok(Value::string("UTF-8")),
        Some(LocaleInfoItem::Days) => Ok(Value::vector(vec![
            Value::string("Sunday"),
            Value::string("Monday"),
            Value::string("Tuesday"),
            Value::string("Wednesday"),
            Value::string("Thursday"),
            Value::string("Friday"),
            Value::string("Saturday"),
        ])),
        Some(LocaleInfoItem::Months) => Ok(Value::vector(vec![
            Value::string("January"),
            Value::string("February"),
            Value::string("March"),
            Value::string("April"),
            Value::string("May"),
            Value::string("June"),
            Value::string("July"),
            Value::string("August"),
            Value::string("September"),
            Value::string("October"),
            Value::string("November"),
            Value::string("December"),
        ])),
        Some(LocaleInfoItem::Paper) => {
            Ok(Value::list(vec![Value::fixnum(210), Value::fixnum(297)]))
        }
        None => Ok(Value::NIL),
    }
}

/// `(display-line-numbers-update-width)` -- compatibility no-op in batch mode.
#[cfg(test)]
pub(crate) fn builtin_display_line_numbers_update_width(args: Vec<Value>) -> EvalResult {
    expect_args("display-line-numbers-update-width", &args, 0)?;
    Ok(Value::NIL)
}

// ===========================================================================
// Eval-dependent builtins
// ===========================================================================

// `backtrace-frame` is implemented in elisp in `lisp/subr.el:6703-6718`,
// delegating to `backtrace-frame--internal` (below). No Rust-level
// `backtrace-frame` primitive exists; a previous stub returning
// synthetic canned frames was removed because it never made it to the
// native subr registry (subr.el's defun wins at runtime) and its fixed
// output did not match GNU semantics.

fn expect_threadp_in_state(
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
) -> Result<(), Flow> {
    if threads.thread_id_from_handle(value).is_some() {
        return Ok(());
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("threadp"), *value],
    ))
}

/// `(backtrace--frames-from-thread THREAD)` -- synthetic backtrace frame list.
#[doc(hidden)]
pub fn builtin_backtrace_frames_from_thread(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("backtrace--frames-from-thread", &args, 1)?;
    expect_threadp_in_state(&eval.threads, &args[0])?;
    Ok(Value::list(vec![Value::list(vec![
        Value::T,
        Value::symbol("backtrace--frames-from-thread"),
        args[0],
    ])]))
}

/// GNU `Fbacktrace__locals` (eval.c:4263-4330): exchange the suffix so each
/// binding's saved side contains its bound value, inspect one activation,
/// then restore the exchange through the normal unwind machinery.
#[doc(hidden)]
pub fn builtin_backtrace_locals(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_min_args("backtrace--locals", &args, 1)?;
    expect_max_args("backtrace--locals", &args, 2)?;
    let nframes = expect_wholenump(&args[0])? as usize;
    if nframes == 0 {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), Value::fixnum(-1)],
        ));
    }
    let base = args.get(1).copied().unwrap_or(Value::NIL);
    let frame_locs = runtime_backtrace_frame_locs_from_base(eval, base)?;
    if frame_locs.get(nframes).is_none() || frame_locs.get(nframes - 1).is_none() {
        return Err(signal(
            "error",
            vec![Value::string("Activation frame not found!")],
        ));
    }
    match frame_locs[nframes] {
        BacktraceFrameLoc::NativeCall { .. } | BacktraceFrameLoc::ItuInlinedFault { .. } => {
            return Ok(Value::NIL);
        }
        BacktraceFrameLoc::ItuEnclosing {
            active_idx,
            enc_idx,
        } => {
            let Some(frame) = eval.itu.active_frames.get(active_idx) else {
                return Ok(Value::NIL);
            };
            let Some(site) = frame.current_site() else {
                return Ok(Value::NIL);
            };
            let Some(enc) = site.enclosing.get(enc_idx) else {
                return Ok(Value::NIL);
            };
            if frame.lexical && enc.binds_locals {
                return Ok(frame.build_locals_alist(
                    &eval.bc_buf,
                    &site.lex_slots,
                    usize::from(enc.locals_inside_count),
                ));
            }
            return Ok(Value::NIL);
        }
        BacktraceFrameLoc::Physical(frame) => {
            // If this physical frame is an active lexical ITU function, report
            // its formal parameters (plus any dynamic specpdl binds between it
            // and the next physical frame).
            if let Some(itu_frame) = eval
                .itu
                .active_frames
                .iter()
                .rev()
                .find(|f| f.owner_specpdl_index == frame && f.lexical)
            {
                return Ok(itu_frame.build_locals_alist(
                    &eval.bc_buf,
                    &itu_frame.frame_map.formal_lex_slots,
                    itu_frame.frame_map.formal_lex_slots.len(),
                ));
            }
            let previous_frame = match frame_locs[nframes - 1] {
                BacktraceFrameLoc::Physical(idx) => idx,
                BacktraceFrameLoc::ItuEnclosing { active_idx, .. }
                | BacktraceFrameLoc::ItuInlinedFault { active_idx } => eval
                    .itu
                    .active_frames
                    .get(active_idx)
                    .map_or(frame, |f| f.owner_specpdl_index),
                BacktraceFrameLoc::NativeCall { .. } => frame_locs[..nframes - 1]
                    .iter()
                    .rev()
                    .find_map(|loc| match *loc {
                        BacktraceFrameLoc::Physical(idx) => Some(idx),
                        BacktraceFrameLoc::ItuEnclosing { active_idx, .. }
                        | BacktraceFrameLoc::ItuInlinedFault { active_idx } => eval
                            .itu
                            .active_frames
                            .get(active_idx)
                            .map(|f| f.owner_specpdl_index),
                        BacktraceFrameLoc::NativeCall { .. } => None,
                    })
                    .unwrap_or(eval.specpdl.len()),
            };
            let count = eval.specpdl.len();
            let distance = count - frame;
            eval.specpdl_swap_suffix_for_backtrace_eval(distance, true)?;
            eval.push_specpdl_with(|| super::eval::SpecBinding::NativeUnwind {
                action: super::eval::NativeUnwindAction::BacktraceEvalRewind { distance },
            });

            let mut result = Value::NIL;
            for index in (frame + 1..=previous_frame).rev() {
                use super::eval::{NativeUnwindAction, SpecBinding};
                let binding = match &eval.specpdl[index] {
                    SpecBinding::Let {
                        sym_id, old_value, ..
                    }
                    | SpecBinding::LetDefault {
                        sym_id, old_value, ..
                    } => Some((*sym_id, old_value.as_plain())),
                    SpecBinding::LetLocal {
                        sym_id, old_value, ..
                    } => Some((*sym_id, *old_value)),
                    SpecBinding::LexicalEnv { old_lexenv } => {
                        Some((eval.internal_interpreter_environment_symbol, *old_lexenv))
                    }
                    SpecBinding::NativeUnwind {
                        action: NativeUnwindAction::OwnerBinding(binding),
                    } => eval.owner_binding_saved_value(*binding),
                    _ => None,
                };
                if let Some((symbol, value)) = binding {
                    if symbol == eval.internal_interpreter_environment_symbol {
                        let mut environment = value;
                        while environment.is_cons() {
                            let binding = environment.cons_car();
                            if binding.is_cons() {
                                result = Value::cons(
                                    Value::cons(binding.cons_car(), binding.cons_cdr()),
                                    result,
                                );
                            }
                            environment = environment.cons_cdr();
                        }
                    } else {
                        result =
                            Value::cons(Value::cons(Value::from_sym_id(symbol), value), result);
                    }
                }
            }
            eval.unbind_to_with_result(count, Ok(result))
        }
    }
}

/// `(backtrace-debug LEVEL FLAG &optional BASE)` -- GNU `Fbacktrace_debug`
/// (`src/eval.c:4016-4029`).
///
/// Sets the `debug_on_exit` bit on the activation frame LEVEL levels down, so
/// that the debugger is entered again when that frame returns.  This is the
/// half of the entry/exit mechanism that Lisp can reach directly;
/// `do_debug_on_call` reaches the same setter from the `debug-on-next-call`
/// side (`src/eval.c:339`).  See `emacs_core::debug_on_call`.
///
/// LEVEL 0 is `backtrace-debug`'s OWN frame: `get_backtrace_starting_at (Qnil)`
/// is `backtrace_top ()` (`src/eval.c:3988`), which is the running subr.
/// Measured under GNU: `(defun f (x) (backtrace-debug 0 t) (* x 3))` debugs
/// `backtrace-debug`'s exit with value `t`, while `(backtrace-debug 1 t)`
/// debugs `f`'s exit with value `(* x 3)`.
///
/// GNU checks LEVEL twice with two different predicates -- see [`expect_fixnum`].
#[doc(hidden)]
pub fn builtin_backtrace_debug(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_min_args("backtrace-debug", &args, 2)?;
    expect_max_args("backtrace-debug", &args, 3)?;
    // eval.c:4022 `CHECK_FIXNUM (level)`.
    let level = expect_fixnum(&args[0])?;
    let base = args.get(2).copied().unwrap_or(Value::NIL);
    // eval.c:4023 `get_backtrace_frame (level, base)`, whose first act is
    // `CHECK_FIXNAT (nframes)` (eval.c:3987) -- the second, stricter check.
    if level < 0 {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), args[0]],
        ));
    }
    let frame_locs = runtime_backtrace_frame_locs_from_base(eval, base)?;
    // eval.c:4025 `if (backtrace_p (pdl))` -- walking off the end of the
    // backtrace is not an error, it is simply nothing to set.
    if let Some(loc) = frame_locs.get(level as usize).copied() {
        let flag = !args[1].is_nil();
        match loc {
            BacktraceFrameLoc::Physical(index) => {
                eval.set_backtrace_debug_on_exit(index, flag);
            }
            BacktraceFrameLoc::ItuEnclosing {
                active_idx,
                enc_idx,
            } => {
                if let Some(frame) = eval.itu.active_frames.get_mut(active_idx) {
                    if frame.virtual_debug_on_exit.len() <= enc_idx {
                        frame.virtual_debug_on_exit.resize(enc_idx + 1, false);
                    }
                    frame.virtual_debug_on_exit[enc_idx] = flag;
                }
            }
            BacktraceFrameLoc::ItuInlinedFault { .. } | BacktraceFrameLoc::NativeCall { .. } => {}
        }
    }
    // eval.c:4028 -- the FLAG is returned, unexamined and uncoerced.
    Ok(args[1])
}

/// `(backtrace-eval EXP NFRAMES &optional BASE)` -- batch-compatible helper.
///
/// GNU `Fbacktrace_eval` (eval.c:4241-4261): temporarily unwind the specpdl
/// suffix above the target frame by swapping each entry's saved and live
/// state in place (`backtrace_eval_unrewind`), evaluate EXP under the older
/// bindings via `eval_sub`, and re-swap on the way out through a recorded
/// native unwind. This is what lets the debugger read and set the lexical
/// variables of the frame it inspects.
#[doc(hidden)]
pub fn builtin_backtrace_eval(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_min_args("backtrace-eval", &args, 2)?;
    expect_max_args("backtrace-eval", &args, 3)?;
    let nframes = expect_wholenump(&args[1])? as usize;
    let base = args.get(2).copied().unwrap_or(Value::NIL);
    let frame_locs = runtime_backtrace_frame_locs_from_base(eval, base)?;
    let Some(target_loc) = frame_locs.get(nframes).copied() else {
        return Err(signal(
            "error",
            vec![Value::string("Activation frame not found!")],
        ));
    };
    let older_physical = frame_locs[nframes + 1..].iter().find_map(|loc| match *loc {
        BacktraceFrameLoc::Physical(idx) => Some(idx),
        _ => None,
    });
    match target_loc {
        BacktraceFrameLoc::NativeCall { .. } => {
            let Some(frame_index) = older_physical else {
                return eval.eval_value(&args[0]);
            };
            let count = eval.specpdl.len();
            let distance = count - frame_index;
            eval.specpdl_swap_suffix_for_backtrace_eval(distance, true)?;
            eval.push_specpdl_with(|| super::eval::SpecBinding::NativeUnwind {
                action: super::eval::NativeUnwindAction::BacktraceEvalRewind { distance },
            });
            let result = eval.eval_value(&args[0]);
            eval.unbind_to_with_result(count, result)
        }
        BacktraceFrameLoc::Physical(frame_index) => {
            // The target frame's own specpdl entry is the last one unbound, exactly
            // as GNU's `distance = specpdl_ptr - pdl` counts it (eval.c:4249).
            let count = eval.specpdl.len();
            let distance = count - frame_index;
            eval.specpdl_swap_suffix_for_backtrace_eval(distance, true)?;
            eval.push_specpdl_with(|| super::eval::SpecBinding::NativeUnwind {
                action: super::eval::NativeUnwindAction::BacktraceEvalRewind { distance },
            });
            let result = eval.eval_value(&args[0]);
            eval.unbind_to_with_result(count, result)
        }
        BacktraceFrameLoc::ItuEnclosing {
            active_idx,
            enc_idx,
        } => {
            let (owner_idx, rebuilt_lexenv) = {
                let Some(frame) = eval.itu.active_frames.get(active_idx) else {
                    return Err(signal(
                        "error",
                        vec![Value::string("Activation frame not found!")],
                    ));
                };
                let lex = if frame.lexical {
                    frame.current_site().and_then(|site| {
                        site.enclosing.get(enc_idx).map(|enc| {
                            frame.build_lexenv_alist(
                                &eval.bc_buf,
                                &site.lex_slots,
                                usize::from(enc.locals_before_count),
                            )
                        })
                    })
                } else {
                    None
                };
                (frame.owner_specpdl_index, lex)
            };
            // Unwind bindings pushed by any physical frames strictly inner to
            // this ITU activation, while keeping dynamic bindings made inside
            // this ITU frame live.
            let inner_phys = frame_locs[..nframes]
                .iter()
                .rev()
                .find_map(|loc| match *loc {
                    BacktraceFrameLoc::Physical(idx) if idx > owner_idx => Some(idx),
                    _ => None,
                });
            let count = eval.specpdl.len();
            if let Some(inner_idx) = inner_phys {
                let distance = count - inner_idx;
                eval.specpdl_swap_suffix_for_backtrace_eval(distance, true)?;
                eval.push_specpdl_with(|| super::eval::SpecBinding::NativeUnwind {
                    action: super::eval::NativeUnwindAction::BacktraceEvalRewind { distance },
                });
            }
            if let Some(new_lexenv) = rebuilt_lexenv {
                let old_lexenv = std::mem::replace(&mut eval.lexenv, new_lexenv);
                eval.push_specpdl_with(|| super::eval::SpecBinding::LexicalEnv { old_lexenv });
            }
            let result = eval.eval_value(&args[0]);
            eval.unbind_to_with_result(count, result)
        }
        BacktraceFrameLoc::ItuInlinedFault { active_idx } => {
            let (owner_idx, rebuilt_lexenv) = {
                let Some(frame) = eval.itu.active_frames.get(active_idx) else {
                    return Err(signal(
                        "error",
                        vec![Value::string("Activation frame not found!")],
                    ));
                };
                let lex = if frame.lexical {
                    frame.current_site().map(|site| {
                        frame.build_lexenv_alist(
                            &eval.bc_buf,
                            &site.lex_slots,
                            site.lex_slots.len(),
                        )
                    })
                } else {
                    None
                };
                (frame.owner_specpdl_index, lex)
            };
            let inner_phys = frame_locs[..nframes]
                .iter()
                .rev()
                .find_map(|loc| match *loc {
                    BacktraceFrameLoc::Physical(idx) if idx > owner_idx => Some(idx),
                    _ => None,
                });
            let count = eval.specpdl.len();
            if let Some(inner_idx) = inner_phys {
                let distance = count - inner_idx;
                eval.specpdl_swap_suffix_for_backtrace_eval(distance, true)?;
                eval.push_specpdl_with(|| super::eval::SpecBinding::NativeUnwind {
                    action: super::eval::NativeUnwindAction::BacktraceEvalRewind { distance },
                });
            }
            if let Some(new_lexenv) = rebuilt_lexenv {
                let old_lexenv = std::mem::replace(&mut eval.lexenv, new_lexenv);
                eval.push_specpdl_with(|| super::eval::SpecBinding::LexicalEnv { old_lexenv });
            }
            let result = eval.eval_value(&args[0]);
            eval.unbind_to_with_result(count, result)
        }
    }
}

fn runtime_backtrace_indirect_function(
    eval: &super::eval::Context,
    function: Value,
) -> Option<Value> {
    match function.kind() {
        ValueKind::Symbol(symbol) => {
            super::builtins::symbols::resolve_indirect_symbol_by_id_in_obarray(
                &eval.obarray,
                symbol,
            )
            .map(|(_, value)| value)
            .or(Some(function))
        }
        ValueKind::T => Some(function),
        ValueKind::Nil => None,
        _ => Some(function),
    }
}

/// Logical frame address in the unified physical + lazy-ITU backtrace.
#[derive(Clone, Copy, Debug)]
enum BacktraceFrameLoc {
    Physical(usize),
    ItuEnclosing {
        active_idx: usize,
        enc_idx: usize,
    },
    ItuInlinedFault {
        active_idx: usize,
    },
    /// A direct call still on the native call chain. `func_bits` is the
    /// symbol the caller named when that word is non-zero, otherwise the
    /// callee function. Arguments are not recovered from the spill slots.
    NativeCall {
        func_bits: u64,
    },
}

/// Snapshot of a single backtrace frame extracted from the specpdl or an active
/// ITU activation's `ItuFrameMap`.
struct BacktraceFrameSnapshot {
    function: Value,
    args: Vec<Value>,
    debug_on_exit: bool,
    /// `true` mirrors GNU `nargs == UNEVALLED` for special forms; `args`
    /// then holds a single element that is the cons list of un-evaluated
    /// argument forms.
    unevalled: bool,
}

fn backtrace_frame_snapshot_at_loc(
    eval: &super::eval::Context,
    loc: BacktraceFrameLoc,
) -> Option<BacktraceFrameSnapshot> {
    match loc {
        BacktraceFrameLoc::Physical(index) => {
            let entry = eval.specpdl.get(index)?;
            let (function, args, debug_on_exit, unevalled) = eval.backtrace_entry_values(entry)?;
            Some(BacktraceFrameSnapshot {
                function,
                args: args.into_iter().collect(),
                debug_on_exit,
                unevalled,
            })
        }
        BacktraceFrameLoc::ItuEnclosing {
            active_idx,
            enc_idx,
        } => {
            let frame = eval.itu.active_frames.get(active_idx)?;
            let site = frame.current_site()?;
            let enc = site.enclosing.get(enc_idx)?;
            let debug_on_exit = frame
                .virtual_debug_on_exit
                .get(enc_idx)
                .copied()
                .unwrap_or(false);
            Some(BacktraceFrameSnapshot {
                function: Value::from_sym_id(enc.head),
                args: vec![enc.raw_args()],
                debug_on_exit,
                unevalled: true,
            })
        }
        BacktraceFrameLoc::ItuInlinedFault { active_idx } => {
            let frame = eval.itu.active_frames.get(active_idx)?;
            let fault = frame.inlined_fault.as_ref()?;
            Some(BacktraceFrameSnapshot {
                function: Value::from_sym_id(fault.sym),
                args: fault.args.iter().copied().collect(),
                debug_on_exit: false,
                unevalled: false,
            })
        }
        BacktraceFrameLoc::NativeCall { func_bits } => Some(BacktraceFrameSnapshot {
            // SAFETY: the chain stores a live symbol or function word.
            function: unsafe { Value::from_bits(func_bits as usize) },
            args: Vec::new(),
            debug_on_exit: false,
            unevalled: false,
        }),
    }
}

/// Collect backtrace frame locations, ordered oldest-first (index 0 = deepest),
/// lazily expanding any active ITU frames inline after their owner frame.
fn collect_backtrace_frame_locs(eval: &mut super::eval::Context) -> Vec<BacktraceFrameLoc> {
    let has_itu = !eval.itu.active_frames_is_empty();
    if has_itu {
        eval.itu.note_backtrace_observed();
    }
    let mut locs = Vec::new();
    for (index, entry) in eval.specpdl.iter().enumerate() {
        let is_bt = matches!(
            entry,
            super::eval::SpecBinding::Backtrace { .. }
                | super::eval::SpecBinding::Backtrace1 { .. }
                | super::eval::SpecBinding::Backtrace2 { .. }
                | super::eval::SpecBinding::BacktraceNative { .. }
        );
        if !is_bt {
            continue;
        }
        locs.push(BacktraceFrameLoc::Physical(index));
        if has_itu {
            for (active_idx, frame) in eval.itu.active_frames.iter().enumerate() {
                if frame.owner_specpdl_index == index {
                    if let Some(site) = frame.current_site() {
                        for enc_idx in 0..site.enclosing.len() {
                            locs.push(BacktraceFrameLoc::ItuEnclosing {
                                active_idx,
                                enc_idx,
                            });
                        }
                    }
                    if frame.inlined_fault.is_some() {
                        locs.push(BacktraceFrameLoc::ItuInlinedFault { active_idx });
                    }
                }
            }
        }
    }
    splice_native_call_frames(eval, &mut locs);
    locs
}

/// Direct-call callees are not specpdl frames. Insert the chain, outermost
/// first, immediately before the physical frame of the native-to-Lisp
/// reentry. A base on that callee then sees the native caller one step out.
/// Later frames that callee pushes (the backtrace subr itself) stay inside.
fn splice_native_call_frames(eval: &super::eval::Context, locs: &mut Vec<BacktraceFrameLoc>) {
    let (frames, reentry) = native_call_chain(eval);
    if frames.is_empty() {
        return;
    }
    let native: Vec<BacktraceFrameLoc> = frames
        .into_iter()
        .map(|func_bits| BacktraceFrameLoc::NativeCall { func_bits })
        .collect();
    let reentry_pos = reentry.and_then(|floor| {
        locs.iter().position(|loc| match loc {
            BacktraceFrameLoc::Physical(idx) => *idx >= floor,
            _ => false,
        })
    });
    let pos = reentry_pos.or_else(|| {
        locs.iter()
            .rposition(|loc| matches!(loc, BacktraceFrameLoc::Physical(_)))
    });
    if let Some(pos) = pos {
        for (i, loc) in native.into_iter().enumerate() {
            locs.insert(pos + i, loc);
        }
    } else {
        let mut merged = native;
        merged.append(locs);
        *locs = merged;
    }
}

/// `(function bits outermost-first, specpdl index of the Lisp reentry)`.
fn native_call_chain(eval: &super::eval::Context) -> (Vec<u64>, Option<usize>) {
    #[cfg(feature = "jit")]
    {
        let Some(cache) = eval.cached_nmjit_era.as_deref() else {
            return (Vec::new(), None);
        };
        let addr = cache
            .active_runtime
            .load(std::sync::atomic::Ordering::Acquire);
        if addr == 0 {
            return (Vec::new(), None);
        }
        let rt = addr as *const crate::emacs_core::jit::parallel::OwnerRuntimeV2;
        let mut bits = Vec::new();
        // SAFETY: the word is published only while that runtime is pinned on
        // this thread, which is the thread reading the backtrace. `on_call`
        // wrote `lisp_reentry_specpdl` before entering the interpreted callee.
        let (mut frame, reentry) = unsafe {
            let runtime = &*rt;
            let reentry = runtime.lisp_reentry_specpdl;
            let reentry =
                if reentry == crate::emacs_core::jit::parallel::OwnerRuntimeV2::NO_LISP_REENTRY {
                    None
                } else {
                    Some(reentry)
                };
            (runtime.current_call_frame(), reentry)
        };
        while !frame.is_null() {
            let f = unsafe { &*frame };
            let word = if f.callee_sym_bits != 0 {
                f.callee_sym_bits
            } else {
                f.func_bits
            };
            if word != 0 {
                bits.push(word);
            }
            frame = f.prev;
        }
        bits.reverse();
        (bits, reentry)
    }
    #[cfg(not(feature = "jit"))]
    {
        let _ = eval;
        (Vec::new(), None)
    }
}

fn runtime_backtrace_frame_locs_from_base(
    eval: &mut super::eval::Context,
    base: Value,
) -> Result<Vec<BacktraceFrameLoc>, Flow> {
    let mut offset = 0usize;
    let mut base_function = base;
    if base.is_cons() {
        let pair_car = base.cons_car();
        let pair_cdr = base.cons_cdr();
        if let Some(raw_offset) = pair_car.as_fixnum() {
            // GNU reads the offset with a bare `XFIXNUM` -- there is no
            // `CHECK_FIXNAT` on the car, unlike the LEVEL argument
            // (`src/eval.c:3966` against `:3986`) -- and spends it in
            // `while (backtrace_p (pdl) && offset-- > 0)` (`src/eval.c:3977`).
            // A negative offset is therefore not an error there, it is a loop
            // that does not run.  Measured, `-Q --batch`, `tmp/l183-p13.el`
            // row 9: `(backtrace-frame 0 '(-1 . f))` answers f's own frame in
            // GNU and signalled `(wrong-type-argument wholenump -1)` here.
            offset = usize::try_from(raw_offset).unwrap_or(0);
            base_function = pair_cdr;
        }
    }

    let frame_locs = collect_backtrace_frame_locs(eval);

    let start_index = if base_function.is_nil() {
        frame_locs.len().checked_sub(1)
    } else {
        let Some(indirect_base) = runtime_backtrace_indirect_function(eval, base_function) else {
            return Ok(Vec::new());
        };
        let mut found = None;
        for (index, loc) in frame_locs.iter().copied().enumerate().rev() {
            let Some(frame) = backtrace_frame_snapshot_at_loc(eval, loc) else {
                continue;
            };
            let Some(indirect_frame) = runtime_backtrace_indirect_function(eval, frame.function)
            else {
                continue;
            };
            if eq_value(&indirect_frame, &indirect_base) {
                found = Some(index);
                break;
            }
        }
        found
    };

    let Some(mut index) = start_index else {
        return Ok(Vec::new());
    };

    while offset > 0 {
        if index == 0 {
            return Ok(Vec::new());
        }
        index -= 1;
        offset -= 1;
    }

    Ok(frame_locs.into_iter().take(index + 1).rev().collect())
}

fn runtime_backtrace_frame_flags(frame: &BacktraceFrameSnapshot) -> Value {
    if frame.debug_on_exit {
        Value::list(vec![Value::symbol(":debug-on-exit"), Value::T])
    } else {
        Value::NIL
    }
}

fn apply_backtrace_callback(
    eval: &mut super::eval::Context,
    function: Value,
    frame: &BacktraceFrameSnapshot,
) -> EvalResult {
    // Matches GNU `backtrace_frame_apply` (eval.c:3993-3998).
    // UNEVALLED frames pass `evald=nil` and the single argument
    // slot (the cons list of un-evaluated forms) directly; otherwise
    // pass `evald=t` and a fresh list of the evaluated argument values.
    let (evald, args) = if frame.unevalled {
        let forms = frame.args.first().copied().unwrap_or(Value::NIL);
        (Value::NIL, forms)
    } else {
        (Value::T, Value::list(frame.args.clone()))
    };
    eval.apply(
        function,
        vec![
            evald,
            frame.function,
            args,
            runtime_backtrace_frame_flags(frame),
        ],
    )
}

fn apply_backtrace_callback_at_loc(
    eval: &mut super::eval::Context,
    function: Value,
    loc: BacktraceFrameLoc,
) -> EvalResult {
    let Some(frame) = backtrace_frame_snapshot_at_loc(eval, loc) else {
        return Ok(Value::NIL);
    };

    let root_scope = eval.save_specpdl_roots();
    eval.push_specpdl_root(function);
    eval.push_specpdl_root(frame.function);
    for arg in frame.args.iter().copied() {
        eval.push_specpdl_root(arg);
    }

    let result = apply_backtrace_callback(eval, function, &frame);
    eval.restore_specpdl_roots(root_scope);
    result
}

/// `(backtrace-frame--internal FUN NFRAMES BASE)` -- compatibility helper.
///
/// Walks the specpdl backtrace entries and feeds frames through the same
/// callback shape that `subr.el` expects.
#[doc(hidden)]
pub fn builtin_backtrace_frame_internal(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("backtrace-frame--internal", &args, 3)?;
    let nframes = expect_wholenump(&args[1])? as usize;
    let frame_locs = runtime_backtrace_frame_locs_from_base(eval, args[2])?;
    let Some(loc) = frame_locs.get(nframes).copied() else {
        return Ok(Value::NIL);
    };
    apply_backtrace_callback_at_loc(eval, args[0], loc)
}

/// `(mapbacktrace FUNCTION &optional BASE)` -- iterate runtime backtrace
/// frames in GNU order, newest first.
#[doc(hidden)]
pub fn builtin_mapbacktrace(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_min_args("mapbacktrace", &args, 1)?;
    expect_max_args("mapbacktrace", &args, 2)?;
    let base = args.get(1).copied().unwrap_or(Value::NIL);
    let frame_locs = runtime_backtrace_frame_locs_from_base(eval, base)?;
    for loc in frame_locs {
        apply_backtrace_callback_at_loc(eval, args[0], loc)?;
    }
    Ok(Value::NIL)
}

/// `(recursion-depth)` -- return the current depth in recursive edits.
#[doc(hidden)]
pub fn builtin_recursion_depth(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("recursion-depth", &args, 0)?;
    Ok(Value::fixnum(eval.recursion_depth() as i64))
}

// ===========================================================================
// Tests
// ===========================================================================
#[cfg(test)]
#[path = "tests/misc_test.rs"]
mod tests;
