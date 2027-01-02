//! Darwin's GNU attribute surface (sysdep.c:4273-4459). Native CPU times are
//! nanoseconds and start times are epoch microseconds, not Linux clock ticks.
use super::*;
use crate::emacs_core::timefns::LispTimeOutput;
#[cfg(target_os = "macos")]
use crate::emacs_core::timefns::{lisp_time_output_from_context, make_lisp_time};
use malachite::integer::Integer;

/// GNU `make_lisp_s_us` (sysdep.c) counts microseconds.
const MICROSECOND_HZ: i64 = 1_000_000;

#[cfg(target_os = "macos")]
pub(super) fn attributes(eval: &mut Context, pid: i64) -> EvalResult {
    let Some(snapshot) = sys::darwin_process_snapshot(pid) else {
        return Ok(Value::NIL);
    };
    let output = lisp_time_output_from_context(eval)?;
    process_attribute_list(eval, |attrs| {
        attrs.add("euid", Value::fixnum(i64::from(snapshot.euid)));
        if let Some(user) = sys::user_name(snapshot.euid) {
            attrs.add("user", user.into_value_by_content());
        }
        attrs.add("egid", Value::fixnum(i64::from(snapshot.egid)));
        if let Some(group) = sys::group_name(snapshot.egid) {
            attrs.add("group", group.into_value_by_content());
        }
        attrs.add_decoded("comm", &snapshot.comm)?;
        attrs.add("state", Value::string(snapshot.state));
        attrs.add("ppid", Value::fixnum(snapshot.ppid));
        attrs.add("pgrp", Value::fixnum(snapshot.pgrp));
        if let Some(tty) = snapshot.tty_name {
            attrs.add("ttname", tty.into_value_by_content());
        }
        attrs.add("tpgid", Value::fixnum(snapshot.tpgid));
        if let Some(usage) = snapshot.usage {
            let cpu_time = |time: sys::DarwinCpuTime| {
                let (seconds, nanos) = time.seconds_and_nanoseconds();
                make_lisp_time(seconds as i64, i64::from(nanos), output)
            };
            attrs.add("utime", cpu_time(usage.user));
            attrs.add("stime", cpu_time(usage.system));
            if let Some(total) = usage.user.checked_add(usage.system) {
                attrs.add("time", cpu_time(total));
            }
            attrs.add("majflt", Value::fixnum(usage.pageins as i64));
        }
        attrs.add("nice", Value::fixnum(snapshot.nice));
        let start = (
            snapshot.start.seconds,
            i64::from(snapshot.start.microseconds),
        );
        attrs.add(
            "start",
            output.from_ticks(
                secs_usecs_to_ticks(start.0, start.1, MICROSECOND_HZ),
                Integer::from(MICROSECOND_HZ),
            ),
        );
        let elapsed = elapsed_time(now_epoch_secs_usecs().unwrap_or(start), start, output);
        attrs.add("etime", elapsed);
        if let Some(memory) = snapshot.memory {
            attrs.add("vsize", Value::fixnum(memory.virtual_kilobytes as i64));
            attrs.add("rss", Value::fixnum(memory.resident_kilobytes as i64));
            attrs.add("thcount", Value::fixnum(i64::from(memory.threads)));
        }
        if let Some(args) = snapshot.args {
            attrs.add_decoded("args", &args)?;
        }
        Ok(())
    })
}

// GNU sysdep.c:4403-4406 subtracts wall-clock times without clamping. i128
// contains the full difference of two i64 epoch seconds in microseconds.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn elapsed_time(now: (i64, i64), start: (i64, i64), output: LispTimeOutput) -> Value {
    let micros = (i128::from(now.0) - i128::from(start.0)) * 1_000_000 + i128::from(now.1)
        - i128::from(start.1);
    output.from_ticks(Integer::from(micros), Integer::from(MICROSECOND_HZ))
}
