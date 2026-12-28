//! macOS main-runloop cooperative dispatch and native AppKit event pumping for
//! `MainThreadTask` execution outside `winit`'s `EventHandler` borrow.
//!
//! # Why a re-entrant `CFRunLoopSource` + Rust queue instead of `_dispatch_main_q`
//!
//! `winit-appkit` holds a `RefCell` mutable borrow on `ApplicationHandler`
//! (`RenderApp`) for the duration of every handler callback (`about_to_wait`,
//! `proxy_wake_up`, `window_event`). Any re-entrant `NSEvent` delivered to a
//! `WinitView` while that borrow is live panics inside `winit-common`.
//!
//! Dispatching `MainThreadTask` onto GCD's serial `_dispatch_main_q` starts
//! the outer task outside `winit`'s borrow, **but** `_dispatch_main_q` is a
//! serial queue: while an outer `MainThreadTask` is actively pumping inside
//! [`MacOsRunLoopPump`], any nested `MainThreadTask`, main-thread GC
//! finalizer, or wake trampoline submitted to `_dispatch_main_q` blocks behind
//! the outer work item and deadlocks.
//!
//! Instead, we enqueue pending [`MainThreadTask`]s in a mutex-guarded
//! [`VecDeque`] and wake Thread 0 via a process-global CoreFoundation
//! `CFRunLoopSource` (`CFRunLoopSource0`) attached to `CFRunLoopGetMain()` in
//! `kCFRunLoopDefaultMode`. CoreFoundation unsets the source's signaled bit
//! *before* invoking its `perform` callback, so signaling the source again
//! from the evaluator thread while an outer task is inside
//! [`MacOsRunLoopPump`] wakes `nextEventMatchingMask:` immediately and fires
//! re-entrantly with zero deadlock:
//! - top-level tasks start on OS Thread 0 *between* `winit` callbacks in
//!   `NSDefaultRunLoopMode` (never inside `winit`'s modal `NsRunFilePanel` or
//!   menu tracking where `EventHandler` is borrowed),
//! - nested `MainThreadTask`s (`Main(A) -> Eval -> Main(B)`) and GC finalizers
//!   (`Main(A) -> Eval -> (garbage-collect)`) run re-entrantly on Thread 0,
//! - [`wake_macos_main_runloop`] wakes `nextEventMatchingMask:` in microseconds
//!   even during nested calls, and
//! - keyboard, mouse, resize, and `RenderCommand`s flow normally through
//!   `NSApplication` and `winit`'s `EventLoopProxy`.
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
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// Sentinel `NSEventType::ApplicationDefined` subtype used by
/// [`wake_macos_main_runloop`] to break `nextEventMatchingMask:` immediately.
const PUMP_WAKE_SUBTYPE: i16 = 0x4E57;
const PUMP_WAKE_MAGIC_DATA1: isize = 0x4E45_4F4D; // "NEOM"
const PUMP_WAKE_MAGIC_DATA2: isize = 0x5741_4B45; // "WAKE"

/// Depth of active blocking `cmd_rx` hold loops on Thread 0 (e.g.
/// `wait_for_deep_fill` during macOS `menuNeedsUpdate:`).
static CMD_RX_HOLD_DEPTH: AtomicUsize = AtomicUsize::new(0);

/// Set by [`wake_macos_main_runloop`] so the `CFRunLoopSource` callback posts
/// our sentinel `ApplicationDefined` `NSEvent` on Thread 0 to break
/// `nextEventMatchingMask:` immediately.
static PUMP_WAKE_REQUESTED: AtomicBool = AtomicBool::new(false);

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

// CoreFoundation stable C ABI (CoreFoundation.framework is always linked by
// AppKit/Foundation on macOS).
#[repr(C)]
struct CFRunLoopSourceContext {
    version: isize,
    info: *mut c_void,
    retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<extern "C" fn(*const c_void)>,
    copy_description: Option<extern "C" fn(*const c_void) -> *const c_void>,
    equal: Option<extern "C" fn(*const c_void, *const c_void) -> u8>,
    hash: Option<extern "C" fn(*const c_void) -> usize>,
    schedule: Option<extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
    cancel: Option<extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
    perform: Option<extern "C" fn(*mut c_void)>,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopSourceCreate(
        allocator: *const c_void,
        order: isize,
        context: *mut CFRunLoopSourceContext,
    ) -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopSourceSignal(source: *mut c_void);
    fn CFRunLoopWakeUp(rl: *mut c_void);
    fn CFRunLoopRunInMode(
        mode: *const c_void,
        seconds: f64,
        return_after_source_handled: u8,
    ) -> i32;
}

/// Process-global `CFRunLoopSource0` registered on `CFRunLoopGetMain()` in
/// `kCFRunLoopDefaultMode`. CoreFoundation guarantees `CFRunLoopSourceSignal`
/// and `CFRunLoopWakeUp` are thread-safe.
struct MainRunLoopSource(*mut c_void);

// SAFETY: `CFRunLoopSourceRef` is an immutable, process-lived CoreFoundation
// object whose signaling API (`CFRunLoopSourceSignal` / `CFRunLoopWakeUp`) is
// explicitly documented as thread-safe by Apple CoreFoundation.
unsafe impl Send for MainRunLoopSource {}
unsafe impl Sync for MainRunLoopSource {}

impl MainRunLoopSource {
    fn create_and_register() -> Self {
        let mut context = CFRunLoopSourceContext {
            version: 0,
            info: std::ptr::null_mut(),
            retain: None,
            release: None,
            copy_description: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(run_loop_source_perform),
        };
        // SAFETY: `CFRunLoopSourceCreate` copies `context` synchronously,
        // `CFRunLoopGetMain()` and `CFRunLoopAddSource` are thread-safe, and
        // the returned source lives for the lifetime of the process.
        let source = unsafe { CFRunLoopSourceCreate(std::ptr::null(), 0, &mut context) };
        assert!(
            !source.is_null(),
            "CFRunLoopSourceCreate failed for Neomacs main-thread scheduler"
        );
        unsafe {
            let main_rl = CFRunLoopGetMain();
            CFRunLoopAddSource(main_rl, source, kCFRunLoopDefaultMode);
        }
        Self(source)
    }

    fn signal_and_wake(&self) {
        // SAFETY: `self.0` is a valid process-lived `CFRunLoopSourceRef` and
        // `CFRunLoopSourceSignal` + `CFRunLoopWakeUp` are thread-safe.
        unsafe {
            CFRunLoopSourceSignal(self.0);
            CFRunLoopWakeUp(CFRunLoopGetMain());
        }
    }
}

struct MainThreadScheduler {
    pending_tasks: Mutex<VecDeque<MainThreadTask>>,
    source: MainRunLoopSource,
}

impl MainThreadScheduler {
    fn global() -> &'static Self {
        static SCHEDULER: OnceLock<MainThreadScheduler> = OnceLock::new();
        SCHEDULER.get_or_init(|| Self {
            pending_tasks: Mutex::new(VecDeque::new()),
            source: MainRunLoopSource::create_and_register(),
        })
    }

    fn enqueue(&self, task: MainThreadTask) {
        {
            let mut guard = self
                .pending_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.push_back(task);
        }
        self.source.signal_and_wake();
    }

    fn pop_next(&self) -> Option<MainThreadTask> {
        let mut guard = self
            .pending_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pop_front()
    }

    fn signal_wake(&self) {
        PUMP_WAKE_REQUESTED.store(true, Ordering::Release);
        self.source.signal_and_wake();
    }
}

/// Drain all currently queued [`MainThreadTask`]s on OS Thread 0.
///
/// Pops one task at a time and releases the queue lock before executing it so
/// nested `MainThreadTask`s or main-thread GC finalizers enqueued during
/// `task.run(&mut pump)` can be popped and executed re-entrantly without
/// deadlock.
fn drain_pending_main_thread_tasks() {
    let scheduler = MainThreadScheduler::global();
    while let Some(task) = scheduler.pop_next() {
        let mut pump = MacOsRunLoopPump;
        task.run(&mut pump);
    }
}

fn post_wake_event_on_main() {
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

extern "C" fn run_loop_source_perform(_info: *mut c_void) {
    // Run any pending tasks first. Because CoreFoundation cleared this
    // source's signaled bit before calling `perform`, any task or wake
    // submitted while we are inside `MacOsRunLoopPump` will re-signal the
    // source and fire re-entrantly inside `nextEventMatchingMask:`.
    drain_pending_main_thread_tasks();
    if PUMP_WAKE_REQUESTED.swap(false, Ordering::AcqRel) {
        post_wake_event_on_main();
    }
}

/// Schedule `task` to run on OS Thread 0 in `NSDefaultRunLoopMode`, outside
/// `winit`'s `EventHandler` borrow and re-entrantly while an outer
/// [`MacOsRunLoopPump`] is active.
pub fn dispatch_on_macos_main_runloop(task: MainThreadTask) {
    MainThreadScheduler::global().enqueue(task);
}

/// Block OS Thread 0 in its run loop, without starting AppKit, until a source
/// is serviced or a minute passes. Queued [`MainThreadTask`]s run inside this
/// call; anything that has to run outside a run loop callback, such as winit's
/// event loop, belongs in the caller's loop after it returns.
///
/// A wake sent before this call is not lost: a signaled source stays signaled
/// until the run loop services it.
pub fn wait_on_macos_main_runloop() {
    const BACKSTOP_SECONDS: f64 = 60.0;
    // Registers the source, so the run loop has something to wait for.
    MainThreadScheduler::global();
    // SAFETY: the mode is a constant CoreFoundation string, and the call runs
    // the calling thread's own run loop.
    unsafe {
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, BACKSTOP_SECONDS, 1);
    }
}

/// Return OS Thread 0 from [`wait_on_macos_main_runloop`].
pub fn interrupt_macos_main_runloop_wait() {
    MainThreadScheduler::global().source.signal_and_wake();
}

/// Wake an active [`MacOsRunLoopPump`] on Thread 0 so it immediately re-checks
/// its readiness predicate (even inside nested main-thread calls).
pub fn wake_macos_main_runloop() {
    MainThreadScheduler::global().signal_wake();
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
            // Execute any nested tasks or main-thread GC finalizers that
            // arrived before entering `nextEventMatchingMask:`.
            drain_pending_main_thread_tasks();
            if is_ready() {
                break;
            }
            // Bounded wait backstop (50ms); `wake_macos_main_runloop()` signals
            // our `CFRunLoopSource` which posts a sentinel event so normal
            // completions wake in microseconds even across nested calls.
            let until = NSDate::dateWithTimeIntervalSinceNow(0.05);
            // SAFETY: running `NSDefaultRunLoopMode` on Thread 0 outside
            // `winit`'s `EventHandler` borrow safely services AppKit input
            // events, `winit`'s `EventLoopProxy` `CFRunLoopSource`, and our
            // re-entrant `MainThreadScheduler` `CFRunLoopSource`.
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
            drain_pending_main_thread_tasks();
        }
    }
}
