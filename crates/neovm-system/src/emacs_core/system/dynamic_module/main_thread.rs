//! Cooperative main-thread trampoline and Mach-O framework affinity detection
//! for dynamic modules that require execution on OS Thread 0 (such as macOS
//! AppKit/WebKit modules; see issue #1446).
//!
//! # Architecture
//!
//! Neomacs runs the native GUI event loop (`winit` / AppKit) on Thread 0 while
//! the Lisp evaluator (`Context` + GC heap) runs on `neomacs-evaluator`.
//!
//! - Pure CPU/IO dynamic modules (`vterm`, `sqlite`, `libgit2`, `tree-sitter`)
//!   use [`ModuleThreadAffinity::EvaluatorThread`] and execute directly on
//!   `neomacs-evaluator` with zero IPC overhead.
//! - Main-thread-affine modules (automatically detected on macOS GUI when the
//!   loaded Mach-O binary links a [`MacOsMainThreadFramework`], or opted in via
//!   the Lisp variable `neomacs-main-thread-modules`) use
//!   [`ModuleThreadAffinity::MainThreadCooperative`].
//!
//! When a `MainThreadCooperative` module entry point (`emacs_module_init` or a
//! `ModuleFunctionObj`) executes:
//! 1. `neomacs-evaluator` dispatches a [`MainThreadTask`] onto Thread 0 and
//!    enters a synchronous RPC server loop while keeping `&mut Context`, GC
//!    thread-locals, `MODULE_CTX`, and `ACTIVE_ENVS` strictly pinned to
//!    `neomacs-evaluator`.
//! 2. Thread 0 installs a scoped [`MainThreadProxySession`] (RAII [`TlsScope`])
//!    and invokes the C/ObjC entry point on Thread 0.
//! 3. Any `emacs_env` callback made by the C/ObjC code hits `module_guard`,
//!    detects the active [`MainThreadProxySession`], sends a stack-pinned
//!    thunk back to `neomacs-evaluator`, and drives [`MainThreadPump::pump_until_ready`]
//!    until `neomacs-evaluator` completes the callback and wakes the pump.
//! 4. Because Thread 0 keeps pumping incoming host commands while waiting for
//!    an `emacs_env` RPC reply, re-entrant `module -> env->funcall -> Lisp ->
//!    DisplayHost` and nested `module -> env->funcall -> Lisp -> module` calls
//!    complete without deadlocking.

use std::any::Any;
use std::cell::Cell;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::protocol::{MainThreadExecutor, MainThreadPump, MainThreadTask};
use neovm_value::tagged::header::ModuleThreadAffinity;
use neovm_value::value::Value;
use strum::IntoEnumIterator;

// ============================================================================
// Strict-provenance pointer transfer wrappers for synchronous main-thread calls
// ============================================================================

/// Transfer a raw `*mut T` across the synchronous main-thread trampoline
/// boundary without integer-to-pointer round-tripping.
///
/// # Safety
/// The caller must guarantee the pointee remains pinned and valid on the
/// evaluator stack for the entire synchronous duration of
/// [`run_on_main_thread_cooperative`].
#[derive(Clone, Copy)]
pub(super) struct SendMutPtr<T>(*mut T);

impl<T> SendMutPtr<T> {
    #[inline]
    pub(super) const fn new(ptr: *mut T) -> Self {
        Self(ptr)
    }

    #[inline]
    pub(super) const fn as_ptr(self) -> *mut T {
        self.0
    }
}

// SAFETY: `SendMutPtr` is crate-private and only constructed for synchronous
// handoffs where the evaluator thread waits in `run_on_main_thread_cooperative`
// until Thread 0 finishes using the pointer.
unsafe impl<T> Send for SendMutPtr<T> {}

/// Transfer a raw `*const T` (or function pointer) across the synchronous
/// main-thread trampoline boundary with strict provenance preserved.
#[derive(Clone, Copy)]
pub(super) struct SendConstPtr<T>(*const T);

impl<T> SendConstPtr<T> {
    #[inline]
    pub(super) const fn new(ptr: *const T) -> Self {
        Self(ptr)
    }

    #[inline]
    pub(super) const fn as_ptr(self) -> *const T {
        self.0
    }
}

// SAFETY: same synchronous handoff invariant as `SendMutPtr`.
unsafe impl<T> Send for SendConstPtr<T> {}

// ============================================================================
// Module thread-affinity classification & Mach-O framework detection
// ============================================================================

/// Lisp variable allowing users or tests to override dynamic-module main-thread
/// dispatch:
/// - `nil` / unbound (default): auto-detect on macOS GUI via Mach-O dylib deps.
/// - `t`: run all newly loaded dynamic modules on the GUI main thread when a
///   [`MainThreadExecutor`] is installed.
/// - list of strings: run modules whose path contains any listed substring on
///   the GUI main thread when a [`MainThreadExecutor`] is installed.
pub(crate) const MAIN_THREAD_MODULES_VAR: &str = "neomacs-main-thread-modules";

/// macOS frameworks whose initialization or UI APIs assert OS Thread 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::EnumIter, strum::IntoStaticStr)]
pub(crate) enum MacOsMainThreadFramework {
    #[strum(serialize = "AppKit.framework/")]
    AppKit,
    #[strum(serialize = "WebKit.framework/")]
    WebKit,
    #[strum(serialize = "WebKitLegacy.framework/")]
    WebKitLegacy,
    #[strum(serialize = "Cocoa.framework/")]
    Cocoa,
    #[strum(serialize = "SwiftUI.framework/")]
    SwiftUI,
    #[strum(serialize = "MetalKit.framework/")]
    MetalKit,
    #[strum(serialize = "AVKit.framework/")]
    AVKit,
    #[strum(serialize = "PDFKit.framework/")]
    PDFKit,
    #[strum(serialize = "Quartz.framework/")]
    Quartz,
}

impl MacOsMainThreadFramework {
    fn from_dylib_install_name(install_name: &str) -> Option<Self> {
        Self::iter().find(|&framework| {
            let marker: &'static str = framework.into();
            install_name.contains(marker)
        })
    }
}

/// Explicit override parsed from `neomacs-main-thread-modules`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MainThreadOverride {
    Auto,
    ForceAll,
    MatchSubstrings(Vec<String>),
}

impl MainThreadOverride {
    fn from_lisp(value: Value) -> Self {
        if value.is_nil() {
            return Self::Auto;
        }
        if value.is_t() {
            return Self::ForceAll;
        }
        let mut patterns = Vec::new();
        let mut cur = value;
        while cur.is_cons() {
            let head = cur.cons_car();
            if head.is_t() {
                return Self::ForceAll;
            }
            if let Some(s) = head.as_utf8_str()
                && !s.is_empty()
            {
                patterns.push(s.to_owned());
            }
            cur = cur.cons_cdr();
        }
        if patterns.is_empty() {
            Self::Auto
        } else {
            Self::MatchSubstrings(patterns)
        }
    }

    fn matches_path(&self, path_str: &str) -> Option<ModuleThreadAffinity> {
        match self {
            Self::Auto => None,
            Self::ForceAll => Some(ModuleThreadAffinity::MainThreadCooperative),
            Self::MatchSubstrings(patterns) => patterns
                .iter()
                .any(|pat| path_str.contains(pat.as_str()))
                .then_some(ModuleThreadAffinity::MainThreadCooperative),
        }
    }
}

/// The executor used while no display host offers one. A macOS daemon runs Lisp
/// on a worker from startup, before it has a display host.
static HOSTLESS_EXECUTOR: OnceLock<Arc<dyn MainThreadExecutor>> = OnceLock::new();

/// Let modules reach the OS main thread in a session without a display host.
/// The first call wins, and the executor serves the rest of the process.
pub fn install_hostless_main_thread_executor(executor: Arc<dyn MainThreadExecutor>) {
    let _ = HOSTLESS_EXECUTOR.set(executor);
}

/// The executor that reaches the OS main thread, or `None` when Lisp has no
/// other thread to hand a module to.
pub(super) fn main_thread_executor(ctx: &Context) -> Option<Arc<dyn MainThreadExecutor>> {
    ctx.local_display_host_ref()
        .and_then(|host| host.main_thread_executor())
        .or_else(|| HOSTLESS_EXECUTOR.get().cloned())
}

/// Resolve the [`ModuleThreadAffinity`] for a dynamic module at `path`.
pub(super) fn classify_module_affinity(
    ctx: &Context,
    path: &Path,
    path_str: &str,
) -> ModuleThreadAffinity {
    if main_thread_executor(ctx).is_none() {
        return ModuleThreadAffinity::EvaluatorThread;
    }

    let override_policy = ctx
        .variables()
        .value_in_buffer_by_name(None, MAIN_THREAD_MODULES_VAR)
        .map(MainThreadOverride::from_lisp)
        .unwrap_or(MainThreadOverride::Auto);
    if let Some(affinity) = override_policy.matches_path(path_str) {
        return affinity;
    }

    if cfg!(target_os = "macos")
        && let Some(framework) = path_detect_macos_main_thread_framework(path)
    {
        tracing::info!(
            ?framework,
            module = %path_str,
            "routing dynamic module to OS main thread via cooperative trampoline"
        );
        return ModuleThreadAffinity::MainThreadCooperative;
    }

    ModuleThreadAffinity::EvaluatorThread
}

/// Read the Mach-O header/load-command bytes of `path` and return the first
/// detected [`MacOsMainThreadFramework`], if any.
///
/// For single-architecture Mach-O images, reads at most 256 KiB from offset 0.
/// For Universal/Fat binaries (`FAT_MAGIC` / `FAT_MAGIC_64`), reads the fat
/// architecture table first and then seeks to each architecture slice to apply
/// a separate 256 KiB header read bound per slice, so framework-linked slices
/// located past the first 256 KiB of a fat binary are still detected without
/// reading multi-megabyte code sections.
pub(super) fn path_detect_macos_main_thread_framework(
    path: &Path,
) -> Option<MacOsMainThreadFramework> {
    const MAX_SLICE_HEADER_READ: usize = 256 * 1024;
    let mut file = File::open(path).ok()?;
    let mut header_prefix = Vec::new();
    file.by_ref()
        .take(MAX_SLICE_HEADER_READ as u64)
        .read_to_end(&mut header_prefix)
        .ok()?;
    let container = MachOContainer::parse(&header_prefix)?;
    match container {
        MachOContainer::Single => macho_slice_detect_framework(&header_prefix),
        MachOContainer::Fat32 { nfat } => {
            let mut slice_buf = Vec::new();
            for i in 0..nfat {
                let entry_off = 8usize.saturating_add(i.saturating_mul(20));
                let slice_off = read_be_u32(&header_prefix, entry_off + 8)? as u64;
                let slice_size = read_be_u32(&header_prefix, entry_off + 12)? as u64;
                let read_len = slice_size.min(MAX_SLICE_HEADER_READ as u64);
                if read_len == 0 {
                    continue;
                }
                slice_buf.clear();
                if file.seek(SeekFrom::Start(slice_off)).is_err() {
                    continue;
                }
                if file
                    .by_ref()
                    .take(read_len)
                    .read_to_end(&mut slice_buf)
                    .is_err()
                {
                    continue;
                }
                if let Some(fw) = macho_slice_detect_framework(&slice_buf) {
                    return Some(fw);
                }
            }
            None
        }
        MachOContainer::Fat64 { nfat } => {
            let mut slice_buf = Vec::new();
            for i in 0..nfat {
                let entry_off = 8usize.saturating_add(i.saturating_mul(32));
                let slice_off = read_be_u64(&header_prefix, entry_off + 8)?;
                let slice_size = read_be_u64(&header_prefix, entry_off + 16)?;
                let read_len = slice_size.min(MAX_SLICE_HEADER_READ as u64);
                if read_len == 0 {
                    continue;
                }
                slice_buf.clear();
                if file.seek(SeekFrom::Start(slice_off)).is_err() {
                    continue;
                }
                if file
                    .by_ref()
                    .take(read_len)
                    .read_to_end(&mut slice_buf)
                    .is_err()
                {
                    continue;
                }
                if let Some(fw) = macho_slice_detect_framework(&slice_buf) {
                    return Some(fw);
                }
            }
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn read_u32(self, bytes: &[u8], offset: usize) -> Option<u32> {
        let slice: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
        Some(match self {
            Self::Little => u32::from_le_bytes(slice),
            Self::Big => u32::from_be_bytes(slice),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MachOContainer {
    Fat32 { nfat: usize },
    Fat64 { nfat: usize },
    Single,
}

impl MachOContainer {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let magic_be = read_be_u32(bytes, 0)?;
        Some(match magic_be {
            FAT_MAGIC => Self::Fat32 {
                nfat: (read_be_u32(bytes, 4)? as usize).min(64),
            },
            FAT_MAGIC_64 => Self::Fat64 {
                nfat: (read_be_u32(bytes, 4)? as usize).min(64),
            },
            _ => Self::Single,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MachOHeader {
    endian: Endian,
    header_size: usize,
}

impl MachOHeader {
    const MH_MAGIC: u32 = 0xFEED_FACE;
    const MH_CIGAM: u32 = 0xCEFA_EDFE;
    const MH_MAGIC_64: u32 = 0xFEED_FACF;
    const MH_CIGAM_64: u32 = 0xCFFA_EDFE;

    fn parse(bytes: &[u8]) -> Option<Self> {
        let magic_le = Endian::Little.read_u32(bytes, 0)?;
        match magic_le {
            Self::MH_MAGIC_64 => Some(Self {
                endian: Endian::Little,
                header_size: 32,
            }),
            Self::MH_CIGAM_64 => Some(Self {
                endian: Endian::Big,
                header_size: 32,
            }),
            Self::MH_MAGIC => Some(Self {
                endian: Endian::Little,
                header_size: 28,
            }),
            Self::MH_CIGAM => Some(Self {
                endian: Endian::Big,
                header_size: 28,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MachOLoadCommand {
    DylibDependency,
    Other,
}

impl MachOLoadCommand {
    const LC_LOAD_DYLIB: u32 = 0x0000_000C;
    const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
    const LC_REEXPORT_DYLIB: u32 = 0x8000_001F;
    const LC_LAZY_LOAD_DYLIB: u32 = 0x0000_0020;
    const LC_LOAD_UPWARD_DYLIB: u32 = 0x8000_0023;

    fn from_raw(cmd: u32) -> Self {
        match cmd {
            Self::LC_LOAD_DYLIB
            | Self::LC_LOAD_WEAK_DYLIB
            | Self::LC_REEXPORT_DYLIB
            | Self::LC_LAZY_LOAD_DYLIB
            | Self::LC_LOAD_UPWARD_DYLIB => Self::DylibDependency,
            _ => Self::Other,
        }
    }
}

const FAT_MAGIC: u32 = 0xCAFE_BABE;
const FAT_MAGIC_64: u32 = 0xCAFE_BABF;

fn read_be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(slice))
}

fn read_be_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice: [u8; 8] = bytes.get(offset..offset.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_be_bytes(slice))
}

/// Inspect a Mach-O single-architecture image or Universal/Fat binary and
/// return the first [`MacOsMainThreadFramework`] referenced by any dylib load
/// command, if any.
#[cfg(test)]
pub(crate) fn macho_detect_main_thread_framework(bytes: &[u8]) -> Option<MacOsMainThreadFramework> {
    let container = MachOContainer::parse(bytes)?;

    match container {
        MachOContainer::Fat32 { nfat } => {
            for i in 0..nfat {
                let entry_off = 8usize.saturating_add(i.saturating_mul(20));
                let slice_off = read_be_u32(bytes, entry_off + 8)? as usize;
                let slice_size = read_be_u32(bytes, entry_off + 12)? as usize;
                let end = slice_off.saturating_add(slice_size).min(bytes.len());
                if slice_off < end
                    && let Some(fw) = macho_slice_detect_framework(&bytes[slice_off..end])
                {
                    return Some(fw);
                }
            }
            None
        }
        MachOContainer::Fat64 { nfat } => {
            for i in 0..nfat {
                let entry_off = 8usize.saturating_add(i.saturating_mul(32));
                let slice_off = read_be_u64(bytes, entry_off + 8)?;
                let slice_size = read_be_u64(bytes, entry_off + 16)?;
                let Ok(start) = usize::try_from(slice_off) else {
                    continue;
                };
                let len = usize::try_from(slice_size).unwrap_or(usize::MAX);
                let end = start.saturating_add(len).min(bytes.len());
                if start < end
                    && let Some(fw) = macho_slice_detect_framework(&bytes[start..end])
                {
                    return Some(fw);
                }
            }
            None
        }
        MachOContainer::Single => macho_slice_detect_framework(bytes),
    }
}

fn macho_slice_detect_framework(bytes: &[u8]) -> Option<MacOsMainThreadFramework> {
    let header = MachOHeader::parse(bytes)?;
    let ncmds = header.endian.read_u32(bytes, 16)?;
    let sizeofcmds = header.endian.read_u32(bytes, 20)?;
    let cmds_end = header
        .header_size
        .saturating_add(sizeofcmds as usize)
        .min(bytes.len());
    let mut cursor = header.header_size;
    for _ in 0..ncmds {
        if cursor.saturating_add(8) > cmds_end {
            break;
        }
        let cmd = header.endian.read_u32(bytes, cursor)?;
        let cmdsize = header.endian.read_u32(bytes, cursor + 4)? as usize;
        if cmdsize < 8 || cursor.saturating_add(cmdsize) > cmds_end {
            break;
        }
        if matches!(
            MachOLoadCommand::from_raw(cmd),
            MachOLoadCommand::DylibDependency
        ) && cmdsize >= 24
            && let Some(name_off) = header.endian.read_u32(bytes, cursor + 8)
        {
            let name_off = name_off as usize;
            if name_off >= 24 && name_off < cmdsize {
                let raw_name = &bytes[cursor + name_off..cursor + cmdsize];
                let nul_len = raw_name
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(raw_name.len());
                if let Ok(install_name) = std::str::from_utf8(&raw_name[..nul_len])
                    && let Some(fw) =
                        MacOsMainThreadFramework::from_dylib_install_name(install_name)
                {
                    return Some(fw);
                }
            }
        }
        cursor += cmdsize;
    }
    None
}

// ============================================================================
// Cooperative bidirectional trampoline (OS Main Thread <-> Evaluator Thread)
// ============================================================================

/// Outcome of executing a dynamic module call via
/// [`run_on_main_thread_cooperative`].
pub(super) enum MainThreadCallOutcome<R> {
    /// The module call returned normally on the OS main thread.
    Returned(R),
    /// A Rust panic unwound out of the module call on the OS main thread.
    Panicked(Box<dyn Any + Send>),
    /// The OS main thread could not accept or finish the task (e.g. shutdown).
    HostUnavailable(String),
}

/// Type-erased one-shot `emacs_env` callback sent from Thread 0 to
/// `neomacs-evaluator`.
struct EvalRpcThunk {
    /// SAFETY: `data` points to an `RpcSlot<F, R>` pinned on Thread 0's stack.
    /// Thread 0 waits inside `MainThreadPump::pump_until_ready` until `done`
    /// is stored `true` (`Ordering::Release`), guaranteeing `data` stays live
    /// and exclusively owned by `neomacs-evaluator` for the entire invocation.
    invoke: unsafe fn(*mut ()),
    data: *mut (),
    done: Arc<AtomicBool>,
}

// SAFETY: `EvalRpcThunk` transfers temporary exclusive access to the caller's
// stack-pinned `RpcSlot` from Thread 0 to `neomacs-evaluator` for the
// synchronous extent of one RPC, synchronized by `done` (`Release`/`Acquire`).
unsafe impl Send for EvalRpcThunk {}

/// Lifetime-erased handle to the current main-thread [`MainThreadPump`].
///
/// Because [`MainThreadProxySession`] is stored on Thread 0's stack and removed
/// by an RAII [`TlsScope`] guard before `MainThreadTask::run` returns, the
/// underlying `&mut dyn MainThreadPump` outlives every use of this handle.
#[derive(Clone, Copy)]
struct PumpHandle {
    /// Pointer to the caller-owned `&mut dyn MainThreadPump` fat-pointer slot
    /// on Thread 0's stack frame.
    slot_ptr: *mut (),
    pump_until_ready: unsafe fn(*mut (), &dyn Fn() -> bool),
}

impl PumpHandle {
    /// # Safety
    /// `pump_slot` must stay pinned on Thread 0's stack for the entire lifetime
    /// of the [`MainThreadProxySession`] holding this handle.
    unsafe fn from_slot(pump_slot: &mut &mut dyn MainThreadPump) -> Self {
        unsafe fn trampoline(raw: *mut (), is_ready: &dyn Fn() -> bool) {
            // SAFETY: `raw` is the live `&mut &mut dyn MainThreadPump` owned
            // exclusively while `PumpTakeGuard` holds this handle.
            let pump: &mut &mut dyn MainThreadPump =
                unsafe { &mut *raw.cast::<&mut dyn MainThreadPump>() };
            (*pump).pump_until_ready(is_ready);
        }
        Self {
            slot_ptr: std::ptr::from_mut(pump_slot).cast::<()>(),
            pump_until_ready: trampoline,
        }
    }

    unsafe fn pump_until_ready(self, is_ready: &dyn Fn() -> bool) {
        // SAFETY: caller holds exclusive access via `PumpTakeGuard`.
        unsafe { (self.pump_until_ready)(self.slot_ptr, is_ready) };
    }
}

/// Active main-thread proxy session installed in thread-local storage on Thread 0
/// for the dynamic extent of one `MainThreadCooperative` module call.
struct MainThreadProxySession {
    rpc_tx: crossbeam_channel::Sender<EvalRpcThunk>,
    /// Exclusive handle to Thread 0's [`MainThreadPump`].
    /// Temporarily taken out (`None`) while pumping inside `proxy_env_call`
    /// so nested [`MainThreadTask`] calls never alias `&mut dyn MainThreadPump`.
    pump: Cell<Option<PumpHandle>>,
}

thread_local! {
    static PROXY_SESSION: Cell<*const MainThreadProxySession> =
        const { Cell::new(std::ptr::null()) };
}

/// Fast-path probe called on every `module_guard` entry: returns `true` only
/// on Thread 0 while executing inside a `MainThreadCooperative` module call.
#[inline]
pub(super) fn in_proxy_session() -> bool {
    PROXY_SESSION.with(|slot| !slot.get().is_null())
}

struct RpcSlot<F, R> {
    body: Option<F>,
    result: Option<R>,
    panic: Option<Box<dyn Any + Send>>,
}

unsafe fn invoke_rpc_slot<F, R>(raw: *mut ())
where
    F: FnOnce() -> R,
{
    // SAFETY: `raw` points to the live stack-pinned `RpcSlot<F, R>` created in
    // `proxy_env_call`; Thread 0 does not touch it again until `done` is `true`.
    let slot = unsafe { &mut *raw.cast::<RpcSlot<F, R>>() };
    let body = slot
        .body
        .take()
        .expect("EvalRpcThunk invoked more than once");
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(value) => slot.result = Some(value),
        Err(payload) => slot.panic = Some(payload),
    }
}

/// RAII guard that temporarily takes the [`PumpHandle`] out of the active
/// [`MainThreadProxySession`], guaranteeing exclusive `&mut` access even when
/// pumping dispatches nested [`MainThreadTask`]s.
struct PumpTakeGuard<'a> {
    cell: &'a Cell<Option<PumpHandle>>,
    handle: PumpHandle,
}

impl<'a> PumpTakeGuard<'a> {
    fn take(cell: &'a Cell<Option<PumpHandle>>) -> Self {
        let handle = cell
            .take()
            .expect("MainThreadPump missing while proxy_env_call is active");
        Self { cell, handle }
    }
}

impl Drop for PumpTakeGuard<'_> {
    fn drop(&mut self) {
        self.cell.set(Some(self.handle));
    }
}

/// Proxy an `emacs_env` vtable body from Thread 0 back to `neomacs-evaluator`
/// while cooperatively pumping host commands on Thread 0.
///
/// # Precondition
/// Caller must have checked [`in_proxy_session()`] is `true`.
pub(super) fn proxy_env_call<F, R>(body: F) -> R
where
    F: FnOnce() -> R,
{
    let session_ptr = PROXY_SESSION.with(|slot| slot.get());
    assert!(
        !session_ptr.is_null(),
        "proxy_env_call invoked outside MainThreadProxySession"
    );
    // SAFETY: `session_ptr` points to the `MainThreadProxySession` owned on
    // Thread 0's call stack above us, kept valid by the `TlsScope` guard.
    let session = unsafe { &*session_ptr };

    let mut slot = RpcSlot {
        body: Some(body),
        result: None,
        panic: None,
    };
    let done = Arc::new(AtomicBool::new(false));
    let thunk = EvalRpcThunk {
        invoke: invoke_rpc_slot::<F, R>,
        data: std::ptr::from_mut(&mut slot).cast::<()>(),
        done: Arc::clone(&done),
    };

    session
        .rpc_tx
        .send(thunk)
        .expect("evaluator RPC loop disconnected while main-thread module call was active");

    {
        let pump_guard = PumpTakeGuard::take(&session.pump);
        // SAFETY: `PumpTakeGuard` exclusively removed `pump_guard.handle` from
        // `session.pump` for the duration of `pump_until_ready`, so no other
        // reference to this `MainThreadPump` exists while pumping.
        unsafe {
            pump_guard
                .handle
                .pump_until_ready(&|| done.load(Ordering::Acquire));
        }
    }

    assert!(
        done.load(Ordering::Acquire),
        "main-thread pump exited before evaluator completed emacs_env RPC"
    );

    if let Some(payload) = slot.panic.take() {
        resume_unwind(payload);
    }
    slot.result
        .take()
        .expect("evaluator RPC completed without populating result")
}

/// Dispatch `run_on_main` onto the OS GUI main thread via `executor`, while
/// serving every `emacs_env` RPC callback synchronously on the current
/// (evaluator) thread until `run_on_main` returns or unwinds.
///
/// The caller must already have `MODULE_CTX` and `ACTIVE_ENVS` installed on
/// the current (evaluator) thread.
pub(super) fn run_on_main_thread_cooperative<R, F>(
    executor: Arc<dyn MainThreadExecutor>,
    run_on_main: F,
) -> MainThreadCallOutcome<R>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    let (rpc_tx, rpc_rx) = crossbeam_channel::unbounded::<EvalRpcThunk>();
    let (done_tx, done_rx) = crossbeam_channel::bounded::<std::thread::Result<R>>(1);

    let task = MainThreadTask::new(move |mut pump: &mut dyn MainThreadPump| {
        // SAFETY: `pump` lives on this stack frame until after `session` and
        // `_scope` drop below.
        let pump_handle = unsafe { PumpHandle::from_slot(&mut pump) };
        let session = MainThreadProxySession {
            rpc_tx,
            pump: Cell::new(Some(pump_handle)),
        };
        let outcome = {
            let _scope =
                neovm_value::tls_scope::TlsScope::new(&PROXY_SESSION, std::ptr::from_ref(&session));
            catch_unwind(AssertUnwindSafe(run_on_main))
        };
        // Drop `session` (closing `rpc_tx`) before signaling completion so
        // `done_rx` cannot race ahead of an unread RPC.
        drop(session);
        let _ = done_tx.send(outcome);
    });

    if let Err(err) = executor.dispatch(task) {
        return MainThreadCallOutcome::HostUnavailable(err);
    }

    /// Ensures Thread 0 is always woken even if an RPC unwinds fatally (e.g.
    /// GC-poisoned abort).
    struct WakeMainOnDrop<'a> {
        done: &'a AtomicBool,
        executor: &'a dyn MainThreadExecutor,
    }

    impl Drop for WakeMainOnDrop<'_> {
        fn drop(&mut self) {
            self.done.store(true, Ordering::Release);
            self.executor.wake_pump();
        }
    }

    let finish = |outcome: Result<std::thread::Result<R>, _>| match outcome {
        Ok(Ok(value)) => MainThreadCallOutcome::Returned(value),
        Ok(Err(payload)) => MainThreadCallOutcome::Panicked(payload),
        Err(_) => MainThreadCallOutcome::HostUnavailable(
            "main thread exited before completing dynamic module call".to_owned(),
        ),
    };

    loop {
        crossbeam_channel::select! {
            recv(rpc_rx) -> msg => match msg {
                Ok(thunk) => {
                    let _wake = WakeMainOnDrop {
                        done: &thunk.done,
                        executor: executor.as_ref(),
                    };
                    // SAFETY: `thunk` is stack-pinned on Thread 0 and waiting
                    // for `_wake` to store `done = true` and wake its pump.
                    unsafe { (thunk.invoke)(thunk.data) };
                }
                Err(_) => return finish(done_rx.recv()),
            },
            recv(done_rx) -> outcome => return finish(outcome),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_macho64_le(dylibs: &[(u32, &str)]) -> Vec<u8> {
        let mut cmds = Vec::new();
        for &(cmd, name) in dylibs {
            let mut name_bytes = name.as_bytes().to_vec();
            name_bytes.push(0);
            let raw_len = 24 + name_bytes.len();
            let padded_len = (raw_len + 7) & !7;
            cmds.extend_from_slice(&cmd.to_le_bytes());
            cmds.extend_from_slice(&(padded_len as u32).to_le_bytes());
            cmds.extend_from_slice(&24u32.to_le_bytes()); // name offset
            cmds.extend_from_slice(&0u32.to_le_bytes()); // timestamp
            cmds.extend_from_slice(&0u32.to_le_bytes()); // current_version
            cmds.extend_from_slice(&0u32.to_le_bytes()); // compat_version
            cmds.extend_from_slice(&name_bytes);
            cmds.resize(cmds.len() + (padded_len - raw_len), 0);
        }
        let mut out = Vec::with_capacity(32 + cmds.len());
        out.extend_from_slice(&MachOHeader::MH_MAGIC_64.to_le_bytes());
        out.extend_from_slice(&0x0100_000Cu32.to_le_bytes()); // CPU_TYPE_ARM64
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&6u32.to_le_bytes()); // MH_DYLIB
        out.extend_from_slice(&(dylibs.len() as u32).to_le_bytes());
        out.extend_from_slice(&(cmds.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // flags
        out.extend_from_slice(&0u32.to_le_bytes()); // reserved
        out.extend_from_slice(&cmds);
        out
    }

    fn build_fat_macho(slices: &[Vec<u8>]) -> Vec<u8> {
        let header_len = 8 + slices.len() * 20;
        let mut out = vec![0u8; header_len];
        out[0..4].copy_from_slice(&FAT_MAGIC.to_be_bytes());
        out[4..8].copy_from_slice(&(slices.len() as u32).to_be_bytes());
        for (idx, slice) in slices.iter().enumerate() {
            let offset = out.len() as u32;
            let size = slice.len() as u32;
            let entry = 8 + idx * 20;
            out[entry + 8..entry + 12].copy_from_slice(&offset.to_be_bytes());
            out[entry + 12..entry + 16].copy_from_slice(&size.to_be_bytes());
            out.extend_from_slice(slice);
        }
        out
    }

    #[test]
    fn macho_scanner_detects_main_thread_frameworks_and_ignores_cpu_only_dylibs() {
        let webkit = build_macho64_le(&[
            (
                MachOLoadCommand::LC_LOAD_DYLIB,
                "/usr/lib/libSystem.B.dylib",
            ),
            (
                MachOLoadCommand::LC_LOAD_DYLIB,
                "/System/Library/Frameworks/WebKit.framework/Versions/A/WebKit",
            ),
        ]);
        assert_eq!(
            macho_detect_main_thread_framework(&webkit),
            Some(MacOsMainThreadFramework::WebKit)
        );

        let weak_appkit = build_macho64_le(&[(
            MachOLoadCommand::LC_LOAD_WEAK_DYLIB,
            "/System/Library/Frameworks/AppKit.framework/Versions/C/AppKit",
        )]);
        assert_eq!(
            macho_detect_main_thread_framework(&weak_appkit),
            Some(MacOsMainThreadFramework::AppKit)
        );

        let reexport_cocoa = build_macho64_le(&[(
            MachOLoadCommand::LC_REEXPORT_DYLIB,
            "/System/Library/Frameworks/Cocoa.framework/Versions/A/Cocoa",
        )]);
        assert_eq!(
            macho_detect_main_thread_framework(&reexport_cocoa),
            Some(MacOsMainThreadFramework::Cocoa)
        );

        let cpu_only = build_macho64_le(&[
            (
                MachOLoadCommand::LC_LOAD_DYLIB,
                "/usr/lib/libSystem.B.dylib",
            ),
            (MachOLoadCommand::LC_LOAD_DYLIB, "/usr/lib/libsqlite3.dylib"),
            (
                MachOLoadCommand::LC_LOAD_DYLIB,
                "/System/Library/Frameworks/Foundation.framework/Versions/C/Foundation",
            ),
        ]);
        assert_eq!(macho_detect_main_thread_framework(&cpu_only), None);

        let fat = build_fat_macho(&[cpu_only, weak_appkit]);
        assert_eq!(
            macho_detect_main_thread_framework(&fat),
            Some(MacOsMainThreadFramework::AppKit)
        );

        // Non-Mach-O and malformed inputs safely return None without panicking.
        assert_eq!(macho_detect_main_thread_framework(b""), None);
        assert_eq!(
            macho_detect_main_thread_framework(b"\x7fELF\x02\x01\x01\x00"),
            None
        );
        assert_eq!(
            macho_detect_main_thread_framework(&MachOHeader::MH_MAGIC_64.to_le_bytes()),
            None
        );
    }

    #[test]
    fn main_thread_override_parses_nil_t_and_substring_lists() {
        struct ScopedHeap(Box<neovm_value::tagged::gc::TaggedHeap>);
        impl Drop for ScopedHeap {
            fn drop(&mut self) {
                // SAFETY: matches installation in `new` on this thread.
                unsafe { neovm_value::tagged::gc::clear_tagged_heap_if_installed(&self.0) };
            }
        }
        let mut heap = Box::new(neovm_value::tagged::gc::TaggedHeap::new());
        let ptr = std::ptr::NonNull::from(&mut *heap);
        // SAFETY: this test owns `heap` on the current thread and clears it on Drop.
        unsafe {
            neovm_value::tagged::gc::install_tagged_heap_root_refusing_foreign(ptr);
        }
        let _scoped = ScopedHeap(heap);

        assert_eq!(
            MainThreadOverride::from_lisp(Value::NIL),
            MainThreadOverride::Auto
        );
        assert_eq!(
            MainThreadOverride::from_lisp(Value::T),
            MainThreadOverride::ForceAll
        );
        let list = Value::list(vec![Value::string("webkit"), Value::string("appkit")]);
        let parsed = MainThreadOverride::from_lisp(list);
        assert_eq!(
            parsed.matches_path("/tmp/libemacs-webkit.dylib"),
            Some(ModuleThreadAffinity::MainThreadCooperative)
        );
        assert_eq!(parsed.matches_path("/tmp/libvterm.dylib"), None);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fn macho_path_detects_framework_slice_beyond_256kib_prefix() {
        let mut large_cpu_slice = build_macho64_le(&[(
            MachOLoadCommand::LC_LOAD_DYLIB,
            "/usr/lib/libSystem.B.dylib",
        )]);
        // Pad the first architecture slice past the 256 KiB per-slice header bound
        // so the second slice starts at offset > 300 KiB.
        large_cpu_slice.resize(300 * 1024, 0);

        let webkit_slice = build_macho64_le(&[(
            MachOLoadCommand::LC_LOAD_DYLIB,
            "/System/Library/Frameworks/WebKit.framework/Versions/A/WebKit",
        )]);

        let fat = build_fat_macho(&[large_cpu_slice, webkit_slice]);
        let dir = tempfile::tempdir().expect("tempdir");
        let file_path = dir.path().join("universal_webkit.dylib");
        std::fs::write(&file_path, &fat).expect("write universal macho");

        assert_eq!(
            path_detect_macos_main_thread_framework(&file_path),
            Some(MacOsMainThreadFramework::WebKit)
        );
    }
}
