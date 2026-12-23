//! Win32's modal size/move loop, as a typed state.
//!
//! A border drag enters that loop inside `DefWindowProc` (`WM_ENTERSIZEMOVE`
//! until `WM_EXITSIZEMOVE`) and does not return to winit's `about_to_wait`.
//! The evaluator publishes a frame and then calls `EventLoopProxy::wake_up`,
//! which posts `USER_EVENT` to winit's thread message window
//! (`winit-win32` `event_loop.rs`, rev `5a3420e`). One present-on-wake trace
//! polled once per size while the mouse was moving and then went silent after
//! the final size; that run stayed stretched for the whole hold (mode line
//! 10→17 px, toolbar 34→117 px). That is one observation of user32's modal
//! loop, not a claim that the loop never dispatches the thread-window wake.
//! The timer does not depend on it.
//!
//! `RedrawRequested` makes a miss worse when a wake does arrive inside a
//! paint. winit's `send_event` buffers anything posted while the handler is
//! borrowed (`runner.rs` `should_buffer`) and does not flush that buffer
//! after `RedrawRequested`.
//!
//! The state here is `InLoop` only after the frame window has seen
//! `WM_ENTERSIZEMOVE`, and `Outside` again on `WM_EXITSIZEMOVE`. While the
//! awaited size is unmet, a timer on that HWND invalidates at a vsync
//! interval. A title-bar move, a hold whose size is already met, and the end
//! of the loop do not arm it. The paint drains the frame channel and presents
//! through the frame coordinator. It does not request another paint. Other platforms
//! never observe the Win32 messages, so the state stays `Outside` and their
//! wake path is unchanged.

use std::sync::Arc;
#[cfg(any(target_os = "windows", test))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU8, Ordering};

/// Observed phase byte: not inside the modal loop.
pub(super) const NATIVE_SIZE_MOVE_OUTSIDE: u8 = 0;
/// Observed phase byte: `WM_ENTERSIZEMOVE` has arrived and `WM_EXITSIZEMOVE` has not.
pub(super) const NATIVE_SIZE_MOVE_IN_LOOP: u8 = 1;

/// Set together with [`NATIVE_SIZE_MOVE_IN_LOOP`] while the awaited size is unmet.
#[cfg(any(target_os = "windows", test))]
pub(super) const NATIVE_SIZE_MOVE_WITHHELD: u8 = 2;

/// One invalidate per timer tick while a resize is withheld. This is the pace
/// of the next drain. It is not a `request_redraw` from a paint that is still
/// awaiting the matching frame.
#[cfg(target_os = "windows")]
pub(super) const NATIVE_SIZE_MOVE_TIMER_MS: u32 = 16;

#[cfg(target_os = "windows")]
const NATIVE_SIZE_MOVE_TIMER_ID: usize = 0x4E31;

/// Whether this window is inside Win32's modal size/move loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum NativeSizeMove {
    #[default]
    Outside,
    InLoop,
}

impl NativeSizeMove {
    pub(super) fn from_observed(value: u8) -> Self {
        if value & NATIVE_SIZE_MOVE_IN_LOOP != 0 {
            Self::InLoop
        } else {
            Self::Outside
        }
    }
}

/// The frame-window timer runs only while the modal loop is waiting for the
/// awaited size. `WM_EXITSIZEMOVE` is `Outside`, so the timer stops there
/// even if a withhold bit is still set.
pub(super) fn size_move_timer_armed(phase: NativeSizeMove, withheld: bool) -> bool {
    phase == NativeSizeMove::InLoop && withheld
}

/// The phase the render thread reads. Tests can force it. Production Windows
/// replaces the atomic with the one the window procedure updates.
#[derive(Debug)]
pub(super) struct NativeSizeMoveWatch {
    phase: Arc<AtomicU8>,
    #[cfg(test)]
    forced: Option<NativeSizeMove>,
    /// Last decision from [`size_move_timer_armed`]. Tests read it. Production
    /// Windows also arms or kills the HWND timer from the same decision.
    #[cfg(test)]
    timer_armed: bool,
}

impl Default for NativeSizeMoveWatch {
    fn default() -> Self {
        Self {
            phase: Arc::new(AtomicU8::new(NATIVE_SIZE_MOVE_OUTSIDE)),
            #[cfg(test)]
            forced: None,
            #[cfg(test)]
            timer_armed: false,
        }
    }
}

impl NativeSizeMoveWatch {
    pub(super) fn phase(&self) -> NativeSizeMove {
        #[cfg(test)]
        if let Some(forced) = self.forced {
            return forced;
        }
        NativeSizeMove::from_observed(self.phase.load(Ordering::Acquire))
    }

    pub(super) fn bind_observed(&mut self, phase: Arc<AtomicU8>) {
        self.phase = phase;
    }

    #[cfg(test)]
    pub(super) fn force(&mut self, phase: NativeSizeMove) {
        self.forced = Some(phase);
    }

    /// Publish whether the awaited size is unmet, and arm or stop the timer
    /// from that fact. A paint after the withhold deadline passes `false`.
    pub(super) fn sync_withheld_timer(&mut self, withheld: bool) {
        let armed = size_move_timer_armed(self.phase(), withheld);
        #[cfg(test)]
        {
            self.timer_armed = armed;
        }
        #[cfg(target_os = "windows")]
        apply_size_move_timer(&self.phase, armed);
        #[cfg(all(not(target_os = "windows"), not(test)))]
        let _ = armed;
    }

    #[cfg(test)]
    pub(super) fn timer_is_armed(&self) -> bool {
        self.timer_armed
    }
}

/// Watch the frame window for `WM_ENTERSIZEMOVE` / `WM_EXITSIZEMOVE`.
///
/// `None` off Windows, and `None` when the window has no HWND. A second call
/// for the same HWND returns the phase already installed. The watch is a
/// thread `WH_CALLWNDPROC` hook, so `GWLP_WNDPROC` stays winit's
/// `public_window_callback`. That pointer is how winit recognizes its windows.
pub(super) fn install(window: &dyn winit::window::Window) -> Option<Arc<AtomicU8>> {
    #[cfg(target_os = "windows")]
    {
        install_win32(window)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
        None
    }
}

#[cfg(target_os = "windows")]
struct InstalledProc {
    phase: Arc<AtomicU8>,
    wts_registered: bool,
}

#[cfg(target_os = "windows")]
fn slots() -> &'static std::sync::Mutex<std::collections::HashMap<isize, InstalledProc>> {
    static SLOTS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<isize, InstalledProc>>,
    > = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// `HHOOK` is `*mut c_void`, which is not `Send`. A static `Mutex` has to be
/// `Sync`, so the hook is stored as the pointer's bits.
#[cfg(target_os = "windows")]
fn hook_slot() -> &'static std::sync::Mutex<Option<usize>> {
    static HOOK: std::sync::OnceLock<std::sync::Mutex<Option<usize>>> = std::sync::OnceLock::new();
    HOOK.get_or_init(|| std::sync::Mutex::new(None))
}

#[cfg(target_os = "windows")]
fn install_win32(window: &dyn winit::window::Window) -> Option<Arc<AtomicU8>> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;

    let handle = window.window_handle().ok()?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return None;
    };
    let hwnd: HWND = handle.hwnd.get() as HWND;
    let key = hwnd as isize;

    {
        let slots = slots().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(installed) = slots.get(&key) {
            return Some(Arc::clone(&installed.phase));
        }
    }

    if !ensure_size_move_hook() {
        return None;
    }
    // Register for WTS session notifications (`WM_WTSSESSION_CHANGE`) matching
    // GNU `src/w32xfns.c`, outside the `slots()` mutex so any Win32 callback
    // cannot re-enter the lock.
    // SAFETY: `hwnd` is a valid live Win32 window created on this thread.
    let wts_registered = unsafe {
        windows_sys::Win32::System::RemoteDesktop::WTSRegisterSessionNotification(
            hwnd,
            windows_sys::Win32::System::RemoteDesktop::NOTIFY_FOR_THIS_SESSION,
        ) != 0
    };
    let phase = Arc::new(AtomicU8::new(NATIVE_SIZE_MOVE_OUTSIDE));
    slots()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .insert(
            key,
            InstalledProc {
                phase: Arc::clone(&phase),
                wts_registered,
            },
        );
    Some(phase)
}

#[cfg(target_os = "windows")]
fn ensure_size_move_hook() -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowsHookExW, WH_CALLWNDPROC};

    note_install_thread();
    {
        let hook = hook_slot().lock().unwrap_or_else(|err| err.into_inner());
        if hook.is_some() {
            return true;
        }
    }
    // SAFETY: a thread hook whose procedure is in this module takes a null
    // module handle. The thread id is the event-loop thread that creates the
    // frame window, which is the thread the modal sizing loop runs on.
    // `SetWindowsHookExW` does not dispatch window messages.
    let installed = unsafe {
        SetWindowsHookExW(
            WH_CALLWNDPROC,
            Some(size_move_hook),
            std::ptr::null_mut(),
            GetCurrentThreadId(),
        )
    };
    if installed.is_null() {
        return false;
    }
    let mut hook = hook_slot().lock().unwrap_or_else(|err| err.into_inner());
    if hook.is_some() {
        // SAFETY: a hook installed on this same thread was recorded while
        // this call was in flight. Drop the spare. `UnhookWindowsHookEx`
        // does not dispatch messages. `installed` is the `HHOOK` just
        // returned for this thread.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx(installed);
        }
    } else {
        *hook = Some(installed as usize);
    }
    true
}

/// The process has one event-loop thread. A second installer on another
/// thread would publish phases the hook never sees.
#[cfg(target_os = "windows")]
fn note_install_thread() {
    use std::sync::atomic::AtomicU32;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;

    static INSTALL_THREAD: AtomicU32 = AtomicU32::new(0);
    // SAFETY: `GetCurrentThreadId` reads the calling thread and does not
    // dispatch messages.
    let tid = unsafe { GetCurrentThreadId() };
    let previous = INSTALL_THREAD.compare_exchange(0, tid, Ordering::AcqRel, Ordering::Acquire);
    debug_assert!(
        previous.is_ok() || previous == Err(tid),
        "the size-move hook is installed on one event-loop thread"
    );
}

#[cfg(target_os = "windows")]
fn phase_for(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<Arc<AtomicU8>> {
    let slots = slots().lock().unwrap_or_else(|err| err.into_inner());
    slots
        .get(&(hwnd as isize))
        .map(|installed| Arc::clone(&installed.phase))
}

/// Set by the Windows `WH_CALLWNDPROC` hook when the OS broadcasts a display
/// topology or RDP/console session transition (`WM_DISPLAYCHANGE`,
/// `WM_WTSSESSION_CHANGE`).
#[cfg(any(target_os = "windows", test))]
static WINDOWS_DISPLAY_TOPOLOGY_DIRTY: AtomicBool = AtomicBool::new(false);

#[cfg(any(target_os = "windows", test))]
fn is_windows_display_topology_message(message: u32) -> bool {
    #[cfg(target_os = "windows")]
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_DISPLAYCHANGE, WM_WTSSESSION_CHANGE};
    #[cfg(not(target_os = "windows"))]
    const WM_DISPLAYCHANGE: u32 = 0x007E;
    #[cfg(not(target_os = "windows"))]
    const WM_WTSSESSION_CHANGE: u32 = 0x02B1;

    matches!(message, WM_DISPLAYCHANGE | WM_WTSSESSION_CHANGE)
}

#[cfg(any(target_os = "windows", test))]
fn note_windows_display_topology_message(message: u32) -> bool {
    if is_windows_display_topology_message(message) {
        WINDOWS_DISPLAY_TOPOLOGY_DIRTY.store(true, Ordering::Release);
        true
    } else {
        false
    }
}

/// Consume whether Windows delivered `WM_DISPLAYCHANGE` or
/// `WM_WTSSESSION_CHANGE` since the last render-thread reconciliation pass.
///
/// Mirrors GNU Emacs's `WM_DISPLAYCHANGE` (`src/w32term.c:6038-6065`) and
/// `WM_WTSSESSION_CHANGE` (`src/w32fns.c:5728`, `src/w32xfns.c:434`) hooks so
/// existing frames re-query live monitor DPI after an RDP-to-local session
/// switch even when Windows omits `WM_DPICHANGED`.
pub(super) fn take_windows_display_change_pending() -> bool {
    #[cfg(any(target_os = "windows", test))]
    {
        WINDOWS_DISPLAY_TOPOLOGY_DIRTY.swap(false, Ordering::AcqRel)
    }
    #[cfg(not(any(target_os = "windows", test)))]
    {
        false
    }
}

#[cfg(target_os = "windows")]
fn observe_size_move(hwnd: windows_sys::Win32::Foundation::HWND, message: u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        KillTimer, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCDESTROY,
    };

    if note_windows_display_topology_message(message) {
        return;
    }

    let Some(phase) = phase_for(hwnd) else {
        return;
    };
    if message == WM_NCDESTROY {
        // SAFETY: the timer id is the one a withheld resize armed on this
        // HWND. Killing it during destruction drops a tick that would
        // otherwise arrive after the slot is gone. Only a window we
        // installed is handled, so other HWNDs on this thread are left alone.
        unsafe {
            KillTimer(hwnd, NATIVE_SIZE_MOVE_TIMER_ID);
        }
        let (removed, empty) = {
            let mut slots = slots().lock().unwrap_or_else(|err| err.into_inner());
            let removed = slots.remove(&(hwnd as isize));
            (removed, slots.is_empty())
        };
        if removed.is_some_and(|proc| proc.wts_registered) {
            // SAFETY: `hwnd` was registered via `WTSRegisterSessionNotification`
            // in `install_win32` and is now being destroyed (`WM_NCDESTROY`).
            unsafe {
                windows_sys::Win32::System::RemoteDesktop::WTSUnRegisterSessionNotification(hwnd);
            }
        }
        if empty {
            let mut hook = hook_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(installed) = hook.take() {
                // SAFETY: `installed` is the bit pattern of the `HHOOK`
                // `ensure_size_move_hook` stored for this thread. No frame
                // window still needs it. The pointer is only passed back to
                // `UnhookWindowsHookEx`.
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx(
                        installed as windows_sys::Win32::UI::WindowsAndMessaging::HHOOK,
                    );
                }
            }
        }
        return;
    }

    if message == WM_ENTERSIZEMOVE {
        // The timer stays stopped until a resize is withheld. A title-bar
        // move and a stationary hold do not present. Touch only the IN_LOOP
        // bit so a duplicate ENTER cannot clear WITHHELD while the timer runs.
        enter_size_move_loop(&phase);
    } else if message == WM_EXITSIZEMOVE {
        leave_size_move_loop(&phase);
        // SAFETY: same HWND and timer id as the matching `SetTimer`.
        unsafe {
            KillTimer(hwnd, NATIVE_SIZE_MOVE_TIMER_ID);
        }
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn size_move_hook(
    code: i32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CWPSTRUCT, CallNextHookEx};

    if code >= 0 && lparam != 0 {
        // SAFETY: `WH_CALLWNDPROC` passes `lparam` as a `CWPSTRUCT` for
        // non-negative codes. The structure is only valid for this call, so
        // the fields are copied before any work that can dispatch.
        let msg = unsafe { &*(lparam as *const CWPSTRUCT) };
        let hwnd = msg.hwnd;
        let message = msg.message;
        observe_size_move(hwnd, message);
    }
    // SAFETY: the hook must forward every message. The hook handle argument
    // is ignored by `CallNextHookEx`.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn size_move_timer(
    hwnd: windows_sys::Win32::Foundation::HWND,
    _message: u32,
    id: usize,
    _time: u32,
) {
    use windows_sys::Win32::Graphics::Gdi::{RDW_INTERNALPAINT, RedrawWindow};

    if id != NATIVE_SIZE_MOVE_TIMER_ID {
        return;
    }
    let fire = phase_for(hwnd).is_some_and(|phase| {
        let bits = phase.load(Ordering::Acquire);
        size_move_timer_armed(
            NativeSizeMove::from_observed(bits),
            bits & NATIVE_SIZE_MOVE_WITHHELD != 0,
        )
    });
    if !fire {
        return;
    }
    // SAFETY: `hwnd` is the frame window the timer was armed on.
    // `RDW_INTERNALPAINT` marks one paint without erasing. The paint handler
    // drains and returns; it does not invalidate again, so the next paint
    // waits for the next timer tick.
    unsafe {
        RedrawWindow(
            hwnd,
            std::ptr::null(),
            std::ptr::null_mut(),
            RDW_INTERNALPAINT,
        );
    }
}

/// Record `WM_ENTERSIZEMOVE` by setting only [`NATIVE_SIZE_MOVE_IN_LOOP`].
///
/// Preserves [`NATIVE_SIZE_MOVE_WITHHELD`] so a duplicate `WM_ENTERSIZEMOVE`
/// while a withheld-resize timer is already armed cannot clear the withheld
/// bit and leave the HWND timer out of sync with the phase byte.
#[cfg(any(target_os = "windows", test))]
fn enter_size_move_loop(phase: &AtomicU8) {
    phase.fetch_or(NATIVE_SIZE_MOVE_IN_LOOP, Ordering::AcqRel);
}

/// Record `WM_EXITSIZEMOVE` by clearing both loop-membership and withheld
/// bits alongside `KillTimer`.
#[cfg(any(target_os = "windows", test))]
fn leave_size_move_loop(phase: &AtomicU8) {
    phase.store(NATIVE_SIZE_MOVE_OUTSIDE, Ordering::Release);
}

/// Atomically set or clear [`NATIVE_SIZE_MOVE_WITHHELD`] while preserving the
/// loop-membership bit. Returns `true` only when the withheld bit actually
/// changed, so callers touch the slot lock and `SetTimer`/`KillTimer` only on
/// state transitions rather than every frame or paint.
#[cfg(any(target_os = "windows", test))]
fn update_withheld_bit(phase: &AtomicU8, armed: bool) -> bool {
    let previous = if armed {
        phase.fetch_or(NATIVE_SIZE_MOVE_WITHHELD, Ordering::AcqRel)
    } else {
        phase.fetch_and(!NATIVE_SIZE_MOVE_WITHHELD, Ordering::AcqRel)
    };
    let was_armed = previous & NATIVE_SIZE_MOVE_WITHHELD != 0;
    was_armed != armed
}

/// Arm or kill the HWND timer and mirror that decision into the phase byte
/// the timer procedure reads. The slot lock is touched only when the withheld
/// bit changes, and is never held across `SetTimer`/`KillTimer`.
#[cfg(target_os = "windows")]
fn apply_size_move_timer(phase: &Arc<AtomicU8>, armed: bool) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

    if !update_withheld_bit(phase, armed) {
        return;
    }
    let hwnd = {
        let slots = slots().lock().unwrap_or_else(|err| err.into_inner());
        slots.iter().find_map(|(key, installed)| {
            Arc::ptr_eq(&installed.phase, phase).then_some(*key as HWND)
        })
    };
    let Some(hwnd) = hwnd else {
        return;
    };
    if armed {
        // SAFETY: `hwnd` is a frame window this process created. A timer
        // procedure is what the modal loop runs: `WM_TIMER` is posted, and
        // `WH_CALLWNDPROC` only sees sent messages. The id is replaced, not
        // stacked, if a withheld resize is reported twice.
        unsafe {
            SetTimer(
                hwnd,
                NATIVE_SIZE_MOVE_TIMER_ID,
                NATIVE_SIZE_MOVE_TIMER_MS,
                Some(size_move_timer),
            );
        }
    } else {
        // SAFETY: same HWND and timer id as the matching `SetTimer`.
        unsafe {
            KillTimer(hwnd, NATIVE_SIZE_MOVE_TIMER_ID);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        NATIVE_SIZE_MOVE_IN_LOOP, NATIVE_SIZE_MOVE_OUTSIDE, NATIVE_SIZE_MOVE_WITHHELD,
        NativeSizeMove, enter_size_move_loop, leave_size_move_loop,
        note_windows_display_topology_message, size_move_timer_armed,
        take_windows_display_change_pending, update_withheld_bit,
    };
    use std::sync::atomic::{AtomicU8, Ordering};

    #[test]
    fn size_move_timer_fires_only_while_withheld_and_stops_on_exit() {
        assert!(size_move_timer_armed(NativeSizeMove::InLoop, true));
        assert!(!size_move_timer_armed(NativeSizeMove::InLoop, false));
        assert!(!size_move_timer_armed(NativeSizeMove::Outside, true));
        assert!(!size_move_timer_armed(NativeSizeMove::Outside, false));
    }

    #[test]
    fn update_withheld_bit_reports_only_state_changes_and_preserves_in_loop() {
        let phase = AtomicU8::new(NATIVE_SIZE_MOVE_IN_LOOP);
        // Repeated unarmed reports are no-ops.
        assert!(!update_withheld_bit(&phase, false));
        assert_eq!(phase.load(Ordering::Acquire), NATIVE_SIZE_MOVE_IN_LOOP);
        // First armed transition sets WITHHELD while keeping IN_LOOP.
        assert!(update_withheld_bit(&phase, true));
        assert_eq!(
            phase.load(Ordering::Acquire),
            NATIVE_SIZE_MOVE_IN_LOOP | NATIVE_SIZE_MOVE_WITHHELD
        );
        // Repeated armed reports do not re-arm SetTimer or touch slots.
        assert!(!update_withheld_bit(&phase, true));
        // Clearing WITHHELD reports one transition and preserves IN_LOOP.
        assert!(update_withheld_bit(&phase, false));
        assert_eq!(phase.load(Ordering::Acquire), NATIVE_SIZE_MOVE_IN_LOOP);
        assert!(!update_withheld_bit(&phase, false));
    }

    #[test]
    fn duplicate_enter_preserves_withheld_bit_and_allows_subsequent_disarm() {
        let phase = AtomicU8::new(NATIVE_SIZE_MOVE_OUTSIDE);
        enter_size_move_loop(&phase);
        assert_eq!(phase.load(Ordering::Acquire), NATIVE_SIZE_MOVE_IN_LOOP);

        // Arm the withheld-resize timer inside the modal loop.
        assert!(update_withheld_bit(&phase, true));
        assert_eq!(
            phase.load(Ordering::Acquire),
            NATIVE_SIZE_MOVE_IN_LOOP | NATIVE_SIZE_MOVE_WITHHELD
        );

        // A duplicate WM_ENTERSIZEMOVE must not clear WITHHELD while the HWND
        // timer is still running.
        enter_size_move_loop(&phase);
        let bits = phase.load(Ordering::Acquire);
        assert_eq!(bits, NATIVE_SIZE_MOVE_IN_LOOP | NATIVE_SIZE_MOVE_WITHHELD);
        assert!(size_move_timer_armed(
            NativeSizeMove::from_observed(bits),
            bits & NATIVE_SIZE_MOVE_WITHHELD != 0,
        ));

        // Disarming afterward still reports a real transition so KillTimer runs.
        assert!(update_withheld_bit(&phase, false));
        assert_eq!(phase.load(Ordering::Acquire), NATIVE_SIZE_MOVE_IN_LOOP);

        // Exit clears both bits.
        assert!(update_withheld_bit(&phase, true));
        leave_size_move_loop(&phase);
        assert_eq!(phase.load(Ordering::Acquire), NATIVE_SIZE_MOVE_OUTSIDE);
    }

    #[test]
    fn windows_display_topology_messages_latch_and_consume_once() {
        let _ = take_windows_display_change_pending();
        assert!(!take_windows_display_change_pending());

        // Unrelated messages do not set the dirty flag.
        assert!(!note_windows_display_topology_message(0x000F)); // WM_PAINT
        assert!(!take_windows_display_change_pending());

        // WM_DISPLAYCHANGE latches and consumes once.
        assert!(note_windows_display_topology_message(0x007E));
        assert!(take_windows_display_change_pending());
        assert!(!take_windows_display_change_pending());

        // WM_WTSSESSION_CHANGE latches and consumes once.
        assert!(note_windows_display_topology_message(0x02B1));
        assert!(take_windows_display_change_pending());
        assert!(!take_windows_display_change_pending());
    }
}
