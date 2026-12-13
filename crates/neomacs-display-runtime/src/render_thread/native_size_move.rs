//! Win32's modal size/move loop, as a typed state.
//!
//! A border drag enters that loop inside `DefWindowProc` (`WM_ENTERSIZEMOVE`
//! until `WM_EXITSIZEMOVE`) and does not return to winit's `about_to_wait`.
//! The evaluator publishes a frame and then calls `EventLoopProxy::wake_up`,
//! which posts `USER_EVENT` to winit's thread message window
//! (`winit-win32` `event_loop.rs`, rev `5a3420e`). The sizing loop dispatches
//! messages for the frame HWND. It does not dispatch that thread-window wake
//! once the mouse has stopped moving: a present-on-wake trace polls once per
//! size during the motion and then goes silent after the final size, and that
//! run stayed stretched for the whole hold (mode line 10→17 px, toolbar
//! 34→117 px).
//!
//! `RedrawRequested` makes the miss worse when a wake does arrive inside a
//! paint. winit's `send_event` buffers anything posted while the handler is
//! borrowed (`runner.rs` `should_buffer`) and does not flush that buffer
//! after `RedrawRequested`.
//!
//! The state here is `InLoop` only after the frame window has seen
//! `WM_ENTERSIZEMOVE`, and `Outside` again on `WM_EXITSIZEMOVE`. While
//! `InLoop`, a timer on that same HWND (which the modal loop does dispatch)
//! invalidates at a vsync interval. The paint drains the frame channel and
//! presents through the frame coordinator. It does not request another paint.
//! Other platforms never observe the Win32 messages, so the state stays
//! `Outside` and their wake path is unchanged.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

/// Observed phase byte: not inside the modal loop.
pub(super) const NATIVE_SIZE_MOVE_OUTSIDE: u8 = 0;
/// Observed phase byte: `WM_ENTERSIZEMOVE` has arrived and `WM_EXITSIZEMOVE` has not.
pub(super) const NATIVE_SIZE_MOVE_IN_LOOP: u8 = 1;

/// One invalidate per timer tick while the loop is idle. This is the pace of
/// the next drain. It is not a `request_redraw` from a paint that is still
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
        match value {
            NATIVE_SIZE_MOVE_IN_LOOP => Self::InLoop,
            _ => Self::Outside,
        }
    }
}

/// What a size-move paint may do after the coordinator returns.
///
/// `WaitForTimer` is not a redraw. The window timer is already armed for the
/// loop. Requesting a redraw from `AwaitingContent` is the busy re-arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SizeMoveFollowUp {
    None,
    WaitForTimer,
}

impl SizeMoveFollowUp {
    /// A paint must not schedule another paint for either follow-up.
    ///
    /// The timer is the only paced wake inside the loop, and an expired
    /// withhold is not a withhold, so both arms are quiet.
    pub(super) fn requests_redraw(self) -> bool {
        match self {
            Self::None | Self::WaitForTimer => false,
        }
    }
}

pub(super) fn size_move_follow_up(phase: NativeSizeMove, withheld: bool) -> SizeMoveFollowUp {
    if phase == NativeSizeMove::InLoop && withheld {
        SizeMoveFollowUp::WaitForTimer
    } else {
        SizeMoveFollowUp::None
    }
}

/// The phase the render thread reads. Tests can force it. Production Windows
/// replaces the atomic with the one the window procedure updates.
#[derive(Debug)]
pub(super) struct NativeSizeMoveWatch {
    phase: Arc<AtomicU8>,
    #[cfg(test)]
    forced: Option<NativeSizeMove>,
}

impl Default for NativeSizeMoveWatch {
    fn default() -> Self {
        Self {
            phase: Arc::new(AtomicU8::new(NATIVE_SIZE_MOVE_OUTSIDE)),
            #[cfg(test)]
            forced: None,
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
    let phase = Arc::new(AtomicU8::new(NATIVE_SIZE_MOVE_OUTSIDE));
    slots()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .insert(
            key,
            InstalledProc {
                phase: Arc::clone(&phase),
            },
        );
    Some(phase)
}

#[cfg(target_os = "windows")]
fn ensure_size_move_hook() -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowsHookExW, WH_CALLWNDPROC};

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

#[cfg(target_os = "windows")]
fn phase_for(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<Arc<AtomicU8>> {
    let slots = slots().lock().unwrap_or_else(|err| err.into_inner());
    slots
        .get(&(hwnd as isize))
        .map(|installed| Arc::clone(&installed.phase))
}

#[cfg(target_os = "windows")]
fn observe_size_move(hwnd: windows_sys::Win32::Foundation::HWND, message: u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        KillTimer, SetTimer, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCDESTROY,
    };

    let Some(phase) = phase_for(hwnd) else {
        return;
    };
    if message == WM_NCDESTROY {
        // SAFETY: the timer id is the one `WM_ENTERSIZEMOVE` armed on this
        // HWND. Killing it during destruction drops a tick that would
        // otherwise arrive after the slot is gone. Only a window we
        // installed is handled, so other HWNDs on this thread are left alone.
        unsafe {
            KillTimer(hwnd, NATIVE_SIZE_MOVE_TIMER_ID);
        }
        let empty = {
            let mut slots = slots().lock().unwrap_or_else(|err| err.into_inner());
            slots.remove(&(hwnd as isize));
            slots.is_empty()
        };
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
        phase.store(NATIVE_SIZE_MOVE_IN_LOOP, Ordering::Release);
        // SAFETY: `hwnd` is a frame window this process created. A timer
        // procedure, rather than a window message, is what the modal loop
        // runs: `WM_TIMER` is posted, and `WH_CALLWNDPROC` only sees sent
        // messages. The id is replaced, not stacked, if enter arrives twice.
        unsafe {
            SetTimer(
                hwnd,
                NATIVE_SIZE_MOVE_TIMER_ID,
                NATIVE_SIZE_MOVE_TIMER_MS,
                Some(size_move_timer),
            );
        }
    } else if message == WM_EXITSIZEMOVE {
        phase.store(NATIVE_SIZE_MOVE_OUTSIDE, Ordering::Release);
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
    let in_loop = phase_for(hwnd)
        .is_some_and(|phase| phase.load(Ordering::Acquire) == NATIVE_SIZE_MOVE_IN_LOOP);
    if !in_loop {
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

#[cfg(test)]
mod tests {
    use super::{NativeSizeMove, SizeMoveFollowUp, size_move_follow_up};

    #[test]
    fn size_move_paint_does_not_rearm_inside_or_after_the_withhold() {
        let waiting = size_move_follow_up(NativeSizeMove::InLoop, true);
        assert_eq!(waiting, SizeMoveFollowUp::WaitForTimer);
        assert!(!waiting.requests_redraw());

        let answered = size_move_follow_up(NativeSizeMove::InLoop, false);
        assert_eq!(answered, SizeMoveFollowUp::None);
        assert!(!answered.requests_redraw());

        assert_eq!(
            size_move_follow_up(NativeSizeMove::Outside, true),
            SizeMoveFollowUp::None
        );
        assert!(!size_move_follow_up(NativeSizeMove::Outside, true).requests_redraw());
    }
}
