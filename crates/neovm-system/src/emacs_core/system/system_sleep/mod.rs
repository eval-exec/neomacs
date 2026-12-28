//! `ns-block-system-sleep` and `ns-unblock-system-sleep` (GNU
//! `src/nsfns.m:3904-3985`).
//!
//! `NSProcessInfo` is thread-safe and needs no `NSApplication`, so these run
//! on the calling thread and work in batch, as they do in GNU.

use std::collections::HashMap;
use std::sync::Mutex;

use neovm_eval::emacs_core::eval::Context;
use neovm_value::emacs_char::to_utf8_lossy;
use neovm_value::error::{EvalResult, LispCondition, expect_args, signal};
use neovm_value::value::Value;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// An activity from `beginActivityWithOptions:reason:` that has not ended.
struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

// SAFETY: the activity is an opaque token. This module only passes it back to
// `NSProcessInfo`, which Apple documents as thread-safe.
unsafe impl Send for Activity {}

#[derive(Default)]
struct SleepBlocks {
    last_token: i64,
    active: HashMap<i64, Activity>,
}

static SLEEP_BLOCKS: Mutex<Option<SleepBlocks>> = Mutex::new(None);

fn with_sleep_blocks<T>(f: impl FnOnce(&mut SleepBlocks) -> T) -> T {
    let mut blocks = SLEEP_BLOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(blocks.get_or_insert_default())
}

/// `(ns-block-system-sleep WHY ALLOW-DISPLAY-SLEEP)`.
pub(crate) fn builtin_ns_block_system_sleep(_eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("ns-block-system-sleep", args, 2)?;
    let why = if args[0].is_nil() {
        "Emacs".to_owned()
    } else {
        let why = args[0].as_lisp_string().ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), args[0]],
            )
        })?;
        to_utf8_lossy(why.as_bytes())
    };
    let mut options = NSActivityOptions::UserInitiated | NSActivityOptions::IdleSystemSleepDisabled;
    if args[1].is_nil() {
        options |= NSActivityOptions::IdleDisplaySleepDisabled;
    }
    let activity = NSProcessInfo::processInfo()
        .beginActivityWithOptions_reason(options, &NSString::from_str(&why));
    let token = with_sleep_blocks(|blocks| {
        blocks.last_token += 1;
        blocks.active.insert(blocks.last_token, Activity(activity));
        blocks.last_token
    });
    Ok(Value::fixnum(token))
}

/// `(ns-unblock-system-sleep TOKEN)`.
pub(crate) fn builtin_ns_unblock_system_sleep(_eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("ns-unblock-system-sleep", args, 1)?;
    // GNU `CHECK_FIXNAT`.
    let token = args[0]
        .as_fixnum()
        .filter(|token| *token >= 0)
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("wholenump"), args[0]],
            )
        })?;
    let Some(Activity(activity)) = with_sleep_blocks(|blocks| blocks.active.remove(&token)) else {
        return Ok(Value::NIL);
    };
    // SAFETY: `activity` came from `beginActivityWithOptions:reason:` and was
    // removed from the table, so it ends exactly once.
    unsafe { NSProcessInfo::processInfo().endActivity(&activity) };
    Ok(Value::T)
}
