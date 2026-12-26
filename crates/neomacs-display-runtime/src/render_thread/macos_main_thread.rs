//! macOS main-runloop cooperative dispatch and native AppKit event pumping for
//! `MainThreadTask` execution outside `winit`'s `EventHandler` borrow.
//!
//! # Why GCD main queue + `NSApplication` pumping
//!
//! `winit-appkit` holds a `RefCell` mutable borrow on `ApplicationHandler`
//! (`RenderApp`) for the duration of every handler callback (`about_to_wait`,
//! `proxy_wake_up`, `window_event`). Any re-entrant `NSEvent` delivered to a
//! `WinitView` while that borrow is live panics inside `winit-common`.
//!
//! By dispatching `MainThreadTask` onto macOS's GCD main queue
//! (`dispatch_get_main_queue()`), the task starts on OS Thread 0 *between*
//! `winit` callbacks when `EventHandler` is unborrowed. While the module waits
//! for a re-entrant `emacs_env` callback (including interactive `read-event`
//! or minibuffer prompts!), [`MacOsRunLoopPump`] pumps `NSApplication` in
//! `NSDefaultRunLoopMode` so:
//! - keyboard, mouse, resize, and window events flow normally through `winit`
//!   into `neomacs-evaluator`,
//! - `RenderCommand`s (minibuffer redraws, sync `DisplayHost` RPCs) execute via
//!   `winit`'s `EventLoopProxy` `CFRunLoopSource`, and
//! - nested `MainThreadTask`s and finalizers dispatched to the main queue run
//!   immediately without deadlock.
//!
//! During a blocking `cmd_rx` modal wait (`wait_for_deep_fill` inside
//! `menuNeedsUpdate:`), [`CmdRxHoldGuard`] marks the hold active so the
//! executor routes through `LifecycleCommand::RunMainThreadTask` instead.

use neomacs_display_protocol::{MainThreadPump, MainThreadTask};
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSEventSubtype, NSEventType,
};
use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSPoint};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Sentinel `NSEventType::ApplicationDefined` subtype used by
/// [`wake_macos_main_runloop`] to break `nextEventMatchingMask:` immediately.
const PUMP_WAKE_SUBTYPE: i16 = 0x4E57;
const PUMP_WAKE_MAGIC_DATA1: isize = 0x4E45_4F4D; // "NEOM"
const PUMP_WAKE_MAGIC_DATA2: isize = 0x5741_4B45; // "WAKE"

/// Depth of active blocking `cmd_rx` hold loops on Thread 0 (e.g.
/// `wait_for_deep_fill` during macOS `menuNeedsUpdate:`).
static CMD_RX_HOLD_DEPTH: AtomicUsize = AtomicUsize::new(0);

/// RAII scope recording that Thread 0 is currently inside a blocking `cmd_rx`
/// hold loop that pumps `LifecycleCommand::RunMainThreadTask` directly rather
/// than returning to `NSApplication`'s top-level run loop.
pub(crate) struct CmdRxHoldGuard;

impl CmdRxHoldGuard {
    pub(crate) fn enter() -> Self {
        CMD_RX_HOLD_DEPTH.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for CmdRxHoldGuard {
    fn drop(&mut self) {
        CMD_RX_HOLD_DEPTH.fetch_sub(1, Ordering::AcqRel);
    }
}

/// True while Thread 0 is inside a blocking `cmd_rx` hold loop.
pub fn in_cmd_rx_hold() -> bool {
    CMD_RX_HOLD_DEPTH.load(Ordering::Acquire) > 0
}

/// True when the current thread is macOS OS Thread 0 (`com.apple.main-thread`).
pub fn is_os_main_thread() -> bool {
    MainThreadMarker::new().is_some()
}

// libSystem (always linked on macOS) exports `_dispatch_main_q` and
// `dispatch_async_f` as part of Apple's stable libdispatch C ABI.
unsafe extern "C" {
    static mut _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

extern "C" fn run_main_thread_task_trampoline(context: *mut c_void) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` was allocated via `Box::into_raw(Box::new(task))` in
    // `dispatch_on_macos_main_runloop` and is consumed exactly once here.
    let task = unsafe { Box::from_raw(context as *mut MainThreadTask) };
    let mut pump = MacOsRunLoopPump;
    task.run(&mut pump);
}

extern "C" fn post_wake_event_on_main(_context: *mut c_void) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let event = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined,
        NSPoint::new(0.0, 0.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        PUMP_WAKE_SUBTYPE,
        PUMP_WAKE_MAGIC_DATA1,
        PUMP_WAKE_MAGIC_DATA2,
    );
    if let Some(event) = event {
        app.postEvent_atStart(&event, true);
    }
}

/// Schedule `task` to run on OS Thread 0 via GCD's main queue, outside
/// `winit`'s `EventHandler` borrow.
pub fn dispatch_on_macos_main_runloop(task: MainThreadTask) {
    let context = Box::into_raw(Box::new(task)) as *mut c_void;
    // SAFETY: `_dispatch_main_q` is macOS's process-global main dispatch queue
    // and `run_main_thread_task_trampoline` reclaims `context` exactly once.
    unsafe {
        dispatch_async_f(
            std::ptr::addr_of_mut!(_dispatch_main_q),
            context,
            run_main_thread_task_trampoline,
        );
    }
}

/// Wake an active [`MacOsRunLoopPump`] on Thread 0 so it immediately re-checks
/// its readiness predicate.
pub fn wake_macos_main_runloop() {
    // SAFETY: scheduling a stateless trampoline on `_dispatch_main_q` is
    // thread-safe and wakes `NSApplication::nextEventMatchingMask:` on Thread 0
    // by posting our sentinel `ApplicationDefined` event from Thread 0.
    unsafe {
        dispatch_async_f(
            std::ptr::addr_of_mut!(_dispatch_main_q),
            std::ptr::null_mut(),
            post_wake_event_on_main,
        );
    }
}

fn is_pump_wake_event(event: &NSEvent) -> bool {
    event.r#type() == NSEventType::ApplicationDefined
        && event.subtype() == NSEventSubtype(PUMP_WAKE_SUBTYPE)
        && event.data1() == PUMP_WAKE_MAGIC_DATA1
        && event.data2() == PUMP_WAKE_MAGIC_DATA2
}

struct MacOsRunLoopPump;

impl MainThreadPump for MacOsRunLoopPump {
    fn pump_until_ready(&mut self, is_ready: &dyn Fn() -> bool) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        while !is_ready() {
            // Bounded wait backstop (50ms); `wake_macos_main_runloop()` posts
            // a sentinel event so normal completions wake in microseconds.
            let until = NSDate::dateWithTimeIntervalSinceNow(0.05);
            // SAFETY: running `NSDefaultRunLoopMode` on Thread 0 outside
            // `winit`'s `EventHandler` borrow safely services both AppKit
            // input events and `winit`'s `EventLoopProxy` `CFRunLoopSource`.
            let event = unsafe {
                app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&until),
                    NSDefaultRunLoopMode,
                    true,
                )
            };
            if let Some(event) = event
                && !is_pump_wake_event(&event)
            {
                app.sendEvent(&event);
                app.updateWindows();
            }
        }
    }
}
