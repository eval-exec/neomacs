//! Platform-aware executable memory provider and `JITBuilder` constructor seam.
//!
//! Every production `JITBuilder` in the JIT subsystem is constructed through
//! [`new_jit_builder`] or [`new_jit_builder_with_isa`] so platform executable
//! memory policies apply uniformly across the persistent module, per-leaf
//! fallback, and parallel (`nmjit`) compilers/trampolines.
//!
//! # macOS Hardened Runtime (`MAP_JIT`)
//!
//! Cranelift's default [`cranelift_jit::SystemMemoryProvider`] allocates code
//! pages via plain anonymous `mmap(PROT_READ | PROT_WRITE)` and later calls
//! `mprotect(PROT_READ | PROT_EXEC)`. Under macOS Hardened Runtime with the
//! minimal `com.apple.security.cs.allow-jit` entitlement (and without the
//! weaker `com.apple.security.cs.allow-unsigned-executable-memory`), macOS
//! denies `PROT_EXEC` on non-`MAP_JIT` anonymous mappings and terminates the
//! process with `SIGKILL` (Code Signature Invalid).
//!
//! On macOS this module installs [`MacosJitMemoryProvider`], which maps
//! executable code regions with `MAP_PRIVATE | MAP_ANON | MAP_JIT` and
//! `PROT_READ | PROT_WRITE`, bump-allocates into the active writable region,
//! and on `finalize()` flushes the instruction cache (`sys_icache_invalidate`)
//! before sealing every newly written region permanently to
//! `PROT_READ | PROT_EXEC` (true page-table W^X with no per-thread
//! `pthread_jit_write_protect_np` state to corrupt across re-entry or `Send`).

use std::io;
use std::ptr::NonNull;
use std::sync::Arc;

use cranelift_codegen::isa::TargetIsa;
use cranelift_jit::JITBuilder;
use cranelift_module::{ModuleError, ModuleResult, default_libcall_names};

#[cfg(target_os = "macos")]
use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider, SystemMemoryProvider};

/// Construct a [`JITBuilder`] for the host ISA with Neomacs's platform
/// executable-memory policy installed.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn new_jit_builder() -> ModuleResult<JITBuilder> {
    let mut builder = JITBuilder::new(default_libcall_names())?;
    configure_platform_memory_provider(&mut builder);
    Ok(builder)
}

/// Construct a [`JITBuilder`] for an explicit `isa` with Neomacs's platform
/// executable-memory policy installed.
pub(crate) fn new_jit_builder_with_isa(isa: Arc<dyn TargetIsa>) -> JITBuilder {
    let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
    configure_platform_memory_provider(&mut builder);
    builder
}

fn configure_platform_memory_provider(builder: &mut JITBuilder) {
    #[cfg(target_os = "macos")]
    {
        builder.memory_provider(Box::new(MacosJitMemoryProvider::new()));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = builder;
    }
}

/// Low-level OS page mapping backend for [`JitCodePool`].
///
/// Separated behind a trait so the pool's state transitions, alignment,
/// rollover, leak-on-drop, and explicit `free_memory` contracts are verified
/// exhaustively on every host OS.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
trait CodeMappingBackend: Send {
    /// Host page size in bytes (must be a non-zero power of two).
    fn page_size(&self) -> usize;

    /// Map a fresh read+write page-aligned region of exactly `len` bytes.
    fn allocate_rw(&mut self, len: usize) -> io::Result<NonNull<u8>>;

    /// Invalidate instruction caches as needed and transition `[ptr, ptr + len)`
    /// permanently from read+write to read+execute.
    ///
    /// # Safety
    ///
    /// `(ptr, len)` must be a live region previously returned by
    /// [`Self::allocate_rw`] that is currently writable and not yet sealed.
    unsafe fn seal_rx(&mut self, ptr: NonNull<u8>, len: usize) -> io::Result<()>;

    /// Unmap `[ptr, ptr + len)` previously returned by [`Self::allocate_rw`].
    ///
    /// # Safety
    ///
    /// `(ptr, len)` must be a live region previously returned by
    /// [`Self::allocate_rw`], and no code or pointer referencing it may be used
    /// after this call.
    unsafe fn unmap(&mut self, ptr: NonNull<u8>, len: usize);
}

/// Lifecycle state of one mapped code region inside [`JitCodePool`].
///
/// Once sealed, a region can never be allocated from or sealed again.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionState {
    /// Region is mapped `PROT_READ | PROT_WRITE`; `[0, position)` is allocated
    /// and `[position, len)` is free for bump allocation.
    Writable { position: usize },
    /// Region has been cache-invalidated and transitioned to
    /// `PROT_READ | PROT_EXEC`. Never written to or re-sealed again.
    SealedExecutable,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug)]
struct MappedRegion {
    base: NonNull<u8>,
    len: usize,
    state: RegionState,
}

/// Page-granular W^X code region pool backing a [`JITMemoryProvider`].
///
/// Matches Cranelift's [`cranelift_jit::SystemMemoryProvider`] lifetime
/// contract:
/// - Ordinary [`Drop`] intentionally leaks mapped regions so finalized function
///   pointers outliving a dropped `JITModule` remain valid.
/// - Explicit [`Self::free_memory`] unmaps every region (both sealed and any
///   partially written unsealed regions from an aborted compile).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
struct JitCodePool<B: CodeMappingBackend> {
    regions: Vec<MappedRegion>,
    backend: B,
}

// SAFETY: `JitCodePool` uniquely owns every `MappedRegion` allocation it tracks,
// and `B: Send` carries no thread-pinned state. Regions transition strictly
// `RW -> RX` via page-table `mprotect` rather than per-thread APRR toggles.
unsafe impl<B: CodeMappingBackend> Send for JitCodePool<B> {}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
impl<B: CodeMappingBackend> JitCodePool<B> {
    fn new(backend: B) -> Self {
        Self {
            regions: Vec::new(),
            backend,
        }
    }

    fn allocate_code(&mut self, size: usize, align: u64) -> io::Result<*mut u8> {
        let page = self.backend.page_size();
        debug_assert!(page.is_power_of_two());

        let align = usize::try_from(align).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "JIT code alignment overflow")
        })?;
        if !align.is_power_of_two() || align > page {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "JIT code alignment must be a power of two no larger than the page size",
            ));
        }

        if let Some(region) = self.regions.last_mut()
            && let RegionState::Writable { position } = &mut region.state
            && let Some(aligned) = align_up_checked(*position, align)
            && let Some(end) = aligned.checked_add(size)
            && end <= region.len
        {
            *position = end;
            // SAFETY: `aligned <= end <= region.len` lies within the live
            // writable mapping starting at `region.base`.
            return Ok(unsafe { region.base.as_ptr().add(aligned) });
        }

        let alloc_len = page_ceil_checked(size.max(1), page).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "JIT code reservation overflow")
        })?;
        let base = self.backend.allocate_rw(alloc_len)?;
        debug_assert_eq!(base.as_ptr() as usize % page, 0);

        self.regions.push(MappedRegion {
            base,
            len: alloc_len,
            state: RegionState::Writable { position: size },
        });
        Ok(base.as_ptr())
    }

    fn finalize(&mut self) -> ModuleResult<()> {
        for region in &mut self.regions {
            match region.state {
                RegionState::SealedExecutable => {}
                RegionState::Writable { .. } => {
                    // SAFETY: `region` was mapped by `self.backend.allocate_rw`
                    // and is still in `Writable` state (not yet sealed).
                    unsafe { self.backend.seal_rx(region.base, region.len) }
                        .map_err(|err| ModuleError::Allocation { err })?;
                    region.state = RegionState::SealedExecutable;
                }
            }
        }
        Ok(())
    }

    /// Unmap all mapped regions (sealed and unsealed).
    ///
    /// # Safety
    ///
    /// Callers must guarantee no live or future execution references any
    /// pointer previously returned by [`Self::allocate_code`].
    unsafe fn free_memory(&mut self) {
        for region in self.regions.drain(..) {
            // SAFETY: caller upholds the `JITMemoryProvider::free_memory`
            // contract that no references to this region remain in use.
            unsafe { self.backend.unmap(region.base, region.len) };
        }
    }
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn align_up_checked(value: usize, align: usize) -> Option<usize> {
    debug_assert!(align.is_power_of_two());
    let mask = align - 1;
    value.checked_add(mask).map(|v| v & !mask)
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn page_ceil_checked(size: usize, page: usize) -> Option<usize> {
    debug_assert!(page.is_power_of_two());
    align_up_checked(size, page)
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::sync::OnceLock;

    // `<libkern/OSCacheControl.h>` in Apple's `libSystem`, linked by default on
    // macOS. Cleans D-cache to PoU and invalidates I-cache on Apple Silicon
    // (no-op on x86_64).
    unsafe extern "C" {
        fn sys_icache_invalidate(start: *mut libc::c_void, len: usize);
    }

    fn host_page_size() -> usize {
        static PAGE: OnceLock<usize> = OnceLock::new();
        *PAGE.get_or_init(|| {
            // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions.
            let raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            assert!(raw > 0, "sysconf(_SC_PAGESIZE) returned non-positive value");
            raw as usize
        })
    }

    pub(super) struct MacosMapJitBackend;

    impl CodeMappingBackend for MacosMapJitBackend {
        fn page_size(&self) -> usize {
            host_page_size()
        }

        fn allocate_rw(&mut self, len: usize) -> io::Result<NonNull<u8>> {
            debug_assert!(len > 0 && len % self.page_size() == 0);
            // SAFETY: private anonymous `MAP_JIT` mapping of `len` bytes.
            // Mapping initially as `PROT_READ | PROT_WRITE` (never `RWX`) keeps
            // unsealed code non-executable and avoids per-thread APRR state.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                    -1,
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            NonNull::new(ptr.cast::<u8>())
                .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "mmap(MAP_JIT) returned null"))
        }

        unsafe fn seal_rx(&mut self, ptr: NonNull<u8>, len: usize) -> io::Result<()> {
            // Clear D-cache / invalidate I-cache BEFORE dropping write
            // permissions (mirrors `cranelift-jit`'s errata ordering).
            // SAFETY: `[ptr, ptr + len)` is a live `RW` `MAP_JIT` mapping.
            unsafe { sys_icache_invalidate(ptr.as_ptr().cast::<libc::c_void>(), len) };

            // SAFETY: `[ptr, ptr + len)` is a page-aligned `MAP_JIT` region
            // whose writes are complete; transitioning to `PROT_READ | PROT_EXEC`
            // is authorized by `com.apple.security.cs.allow-jit` under Hardened
            // Runtime.
            let rc = unsafe {
                libc::mprotect(
                    ptr.as_ptr().cast::<libc::c_void>(),
                    len,
                    libc::PROT_READ | libc::PROT_EXEC,
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }

            // Serialize instruction fetch after the page-table permission change.
            #[cfg(target_arch = "aarch64")]
            // SAFETY: `isb` is a pure instruction-stream synchronization barrier
            // with no stack or memory side effects.
            unsafe {
                core::arch::asm!("isb", options(nostack, nomem));
            }

            Ok(())
        }

        unsafe fn unmap(&mut self, ptr: NonNull<u8>, len: usize) {
            // SAFETY: caller guarantees `(ptr, len)` came from `allocate_rw`
            // and no live code executes out of it.
            let rc = unsafe { libc::munmap(ptr.as_ptr().cast::<libc::c_void>(), len) };
            debug_assert_eq!(
                rc,
                0,
                "munmap(MAP_JIT) failed: {}",
                io::Error::last_os_error()
            );
        }
    }

    /// macOS Hardened-Runtime-compatible [`JITMemoryProvider`].
    ///
    /// Routes executable code allocations through [`JitCodePool<MacosMapJitBackend>`]
    /// (`MAP_JIT` + `RW -> RX`) and delegates writable/read-only data sections to
    /// Cranelift's [`SystemMemoryProvider`].
    pub(super) struct MacosJitMemoryProvider {
        code: JitCodePool<MacosMapJitBackend>,
        other: SystemMemoryProvider,
    }

    impl MacosJitMemoryProvider {
        pub(super) fn new() -> Self {
            Self {
                code: JitCodePool::new(MacosMapJitBackend),
                other: SystemMemoryProvider::new(),
            }
        }
    }

    impl JITMemoryProvider for MacosJitMemoryProvider {
        fn allocate(
            &mut self,
            size: usize,
            align: u64,
            kind: JITMemoryKind,
        ) -> io::Result<*mut u8> {
            match kind {
                JITMemoryKind::Executable => self.code.allocate_code(size, align),
                JITMemoryKind::Writable | JITMemoryKind::ReadOnly => {
                    self.other.allocate(size, align, kind)
                }
            }
        }

        unsafe fn free_memory(&mut self) {
            // SAFETY: forwarded under the `JITMemoryProvider::free_memory` contract.
            unsafe {
                self.code.free_memory();
                self.other.free_memory();
            }
        }

        fn finalize(&mut self, branch_protection: BranchProtection) -> ModuleResult<()> {
            self.code.finalize()?;
            self.other.finalize(branch_protection)
        }
    }
}

#[cfg(target_os = "macos")]
use macos::MacosJitMemoryProvider;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::rc::Rc;

    #[derive(Debug, Default)]
    struct FakeBackendLog {
        allocated: Vec<(usize, usize)>,
        sealed: Vec<(usize, usize)>,
        unmapped: Vec<(usize, usize)>,
        fail_seal_on_call: Option<usize>,
        seal_calls: usize,
    }

    struct FakeMappingBackend {
        page_size: usize,
        buffers: BTreeMap<usize, Box<[u8]>>,
        log: Rc<RefCell<FakeBackendLog>>,
    }

    // SAFETY: only used inside single-threaded unit tests.
    unsafe impl Send for FakeMappingBackend {}

    impl FakeMappingBackend {
        fn new(page_size: usize) -> (Self, Rc<RefCell<FakeBackendLog>>) {
            let log = Rc::new(RefCell::new(FakeBackendLog::default()));
            (
                Self {
                    page_size,
                    buffers: BTreeMap::new(),
                    log: Rc::clone(&log),
                },
                log,
            )
        }
    }

    impl CodeMappingBackend for FakeMappingBackend {
        fn page_size(&self) -> usize {
            self.page_size
        }

        fn allocate_rw(&mut self, len: usize) -> io::Result<NonNull<u8>> {
            assert_eq!(len % self.page_size, 0);
            // Over-allocate so we can return a `page_size`-aligned slice start.
            let mut backing = vec![0u8; len + self.page_size].into_boxed_slice();
            let raw = backing.as_mut_ptr() as usize;
            let aligned = align_up_checked(raw, self.page_size).expect("aligned ptr");
            self.buffers.insert(aligned, backing);
            self.log.borrow_mut().allocated.push((aligned, len));
            Ok(NonNull::new(aligned as *mut u8).expect("non-null"))
        }

        unsafe fn seal_rx(&mut self, ptr: NonNull<u8>, len: usize) -> io::Result<()> {
            let mut log = self.log.borrow_mut();
            log.seal_calls += 1;
            if log.fail_seal_on_call == Some(log.seal_calls) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected seal failure",
                ));
            }
            let addr = ptr.as_ptr() as usize;
            assert!(self.buffers.contains_key(&addr), "sealing unknown region");
            log.sealed.push((addr, len));
            Ok(())
        }

        unsafe fn unmap(&mut self, ptr: NonNull<u8>, len: usize) {
            let addr = ptr.as_ptr() as usize;
            assert!(
                self.buffers.remove(&addr).is_some(),
                "unmapping unknown or already-unmapped region"
            );
            self.log.borrow_mut().unmapped.push((addr, len));
        }
    }

    #[test]
    fn pool_bumps_within_writable_region_and_starts_fresh_region_after_seal() {
        let (backend, log) = FakeMappingBackend::new(4096);
        let mut pool = JitCodePool::new(backend);

        let p1 = pool.allocate_code(24, 16).expect("alloc 1");
        let p2 = pool.allocate_code(32, 32).expect("alloc 2");
        assert_eq!(p2 as usize, (p1 as usize) + 32);
        assert_eq!(log.borrow().allocated.len(), 1);
        assert_eq!(log.borrow().allocated[0].1, 4096);

        // Seal transitions region 0 to SealedExecutable once.
        pool.finalize().expect("finalize 1");
        assert_eq!(log.borrow().sealed.len(), 1);

        // Calling finalize again without new allocations does not re-seal.
        pool.finalize().expect("finalize idempotent");
        assert_eq!(log.borrow().sealed.len(), 1);

        // Post-seal allocation must never reuse the sealed region.
        let p3 = pool.allocate_code(16, 16).expect("alloc 3");
        assert_ne!(p3 as usize / 4096, p1 as usize / 4096);
        assert_eq!(log.borrow().allocated.len(), 2);

        // Second finalize seals ONLY region 1.
        pool.finalize().expect("finalize 2");
        assert_eq!(log.borrow().sealed.len(), 2);
        assert_eq!(log.borrow().sealed[0].0, p1 as usize);
        assert_eq!(log.borrow().sealed[1].0, p3 as usize);

        // SAFETY: test owns all allocations and never executes them.
        unsafe { pool.free_memory() };
        assert_eq!(log.borrow().unmapped.len(), 2);
    }

    #[test]
    fn pool_rollover_and_partial_seal_failure_retry() {
        let (backend, log) = FakeMappingBackend::new(4096);
        log.borrow_mut().fail_seal_on_call = Some(2);
        let mut pool = JitCodePool::new(backend);

        let _p1 = pool.allocate_code(3000, 16).expect("alloc 1");
        // Does not fit in remaining 1096 bytes -> rolls over to region 1 while
        // region 0 remains Writable.
        let _p2 = pool.allocate_code(5000, 16).expect("alloc 2");
        assert_eq!(log.borrow().allocated.len(), 2);
        assert_eq!(log.borrow().allocated[0].1, 4096);
        assert_eq!(log.borrow().allocated[1].1, 8192);

        // First finalize seals region 0, fails on region 1.
        let err = pool.finalize().expect_err("expected injected seal failure");
        assert!(matches!(err, ModuleError::Allocation { .. }));
        assert_eq!(log.borrow().sealed.len(), 1);
        assert_eq!(pool.regions[0].state, RegionState::SealedExecutable);
        assert!(matches!(
            pool.regions[1].state,
            RegionState::Writable { .. }
        ));

        // Retry seals ONLY region 1 without re-sealing region 0.
        pool.finalize().expect("retry finalize");
        assert_eq!(log.borrow().sealed.len(), 2);
        assert_eq!(pool.regions[1].state, RegionState::SealedExecutable);

        // SAFETY: test owns all allocations.
        unsafe { pool.free_memory() };
        assert_eq!(log.borrow().unmapped.len(), 2);
    }

    #[test]
    fn pool_drop_leaks_by_default_and_free_memory_unmaps_unsealed_too() {
        let (backend, log) = FakeMappingBackend::new(4096);
        {
            let mut pool = JitCodePool::new(backend);
            let _ = pool.allocate_code(64, 16).expect("alloc");
            pool.finalize().expect("finalize");
        }
        // Dropping without explicit `free_memory` intentionally leaves regions
        // mapped (matching `SystemMemoryProvider`).
        assert!(log.borrow().unmapped.is_empty());

        // Calling `free_memory` before `finalize` still unmaps unsealed regions
        // (matching `ExecutableMemory::drop` on aborted compilation).
        let (backend2, log2) = FakeMappingBackend::new(4096);
        let mut pool2 = JitCodePool::new(backend2);
        let _ = pool2.allocate_code(64, 16).expect("alloc unsealed");
        // SAFETY: test owns all allocations.
        unsafe { pool2.free_memory() };
        assert_eq!(log2.borrow().unmapped.len(), 1);
        assert!(log2.borrow().sealed.is_empty());
    }

    #[test]
    fn pool_validates_alignment_and_handles_zero_size() {
        let (backend, log) = FakeMappingBackend::new(4096);
        let mut pool = JitCodePool::new(backend);

        assert!(pool.allocate_code(16, 0).is_err());
        assert!(pool.allocate_code(16, 3).is_err());
        assert!(pool.allocate_code(16, 8192).is_err());

        let p0 = pool.allocate_code(0, 16).expect("zero-size alloc");
        assert!(!p0.is_null());
        assert_eq!(log.borrow().allocated.len(), 1);
        assert_eq!(log.borrow().allocated[0].1, 4096);

        // SAFETY: test owns all allocations.
        unsafe { pool.free_memory() };
        assert_eq!(log.borrow().unmapped.len(), 1);
    }

    /// Architecture guard: every production `JITBuilder` in the JIT subsystem
    /// must go through `jit::memory::{new_jit_builder, new_jit_builder_with_isa}`
    /// so macOS Hardened Runtime (`MAP_JIT`) can never be bypassed by a new
    /// compiler or trampoline.
    #[test]
    fn production_jit_sources_use_platform_jit_builder_seam() {
        fn walk(dir: &Path, violations: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).expect("read jit dir") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n == "tests") {
                        continue;
                    }
                    walk(&path, violations);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    if path.file_name().is_some_and(|n| n == "memory.rs") {
                        continue;
                    }
                    let contents = std::fs::read_to_string(&path).expect("read source");
                    // Only inspect production code before any inline `#[cfg(test)] mod tests`.
                    let prod_slice = contents.split("\n#[cfg(test)]").next().unwrap_or(&contents);
                    for (idx, line) in prod_slice.lines().enumerate() {
                        let trimmed = line.trim_start();
                        if trimmed.starts_with("//") {
                            continue;
                        }
                        if trimmed.contains("JITBuilder::new(")
                            || trimmed.contains("JITBuilder::with_isa(")
                        {
                            violations.push(format!("{}:{}: {}", path.display(), idx + 1, trimmed));
                        }
                    }
                }
            }
        }

        let jit_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emacs_core/runtime/jit");
        let mut violations = Vec::new();
        walk(&jit_root, &mut violations);
        assert!(
            violations.is_empty(),
            "production JIT code must construct JITBuilder via jit::memory::{{new_jit_builder, new_jit_builder_with_isa}}:\n{}",
            violations.join("\n")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_map_jit_provider_executes_multiple_finalized_functions_and_frees() {
        use cranelift_codegen::ir::{
            AbiParam, Function, InstBuilder, Signature, UserFuncName, types,
        };
        use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
        use cranelift_jit::JITModule;
        use cranelift_module::{Linkage, Module};

        let builder = new_jit_builder().expect("host JIT builder");
        let mut module = JITModule::new(builder);
        let config = module.target_config();
        let mut sig = Signature::new(config.default_call_conv);
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));

        let define_add = |module: &mut JITModule, name: &str, addend: i64| -> *const u8 {
            let mut func = Function::with_name_signature(UserFuncName::user(0, 0), sig.clone());
            let mut fbctx = FunctionBuilderContext::new();
            {
                let mut fb = FunctionBuilder::new(&mut func, &mut fbctx);
                let block = fb.create_block();
                fb.append_block_params_for_function_params(block);
                fb.switch_to_block(block);
                fb.seal_block(block);
                let arg = fb.block_params(block)[0];
                let k = fb.ins().iconst(types::I64, addend);
                let sum = fb.ins().iadd(arg, k);
                fb.ins().return_(&[sum]);
                fb.finalize(config);
            }
            let fid = module
                .declare_function(name, Linkage::Local, &sig)
                .expect("declare");
            let mut ctx = module.make_context();
            ctx.func = func;
            module.define_function(fid, &mut ctx).expect("define");
            module.clear_context(&mut ctx);
            module.finalize_definitions().expect("finalize");
            module.get_finalized_function(fid)
        };

        // Finalize two functions sequentially to verify post-seal rollover into
        // a second `MAP_JIT` region without touching the first sealed region.
        let p1 = define_add(&mut module, "__neovm_map_jit_test_1", 17);
        let p2 = define_add(&mut module, "__neovm_map_jit_test_2", 99);

        // SAFETY: both pointers were finalized with signature `extern "C" fn(i64) -> i64`
        // and `module` stays alive until after both calls return.
        unsafe {
            let f1: unsafe extern "C" fn(i64) -> i64 = core::mem::transmute(p1);
            let f2: unsafe extern "C" fn(i64) -> i64 = core::mem::transmute(p2);
            assert_eq!(f1(25), 42);
            assert_eq!(f2(1), 100);
            assert_eq!(f1(100), 117);
            module.free_memory();
        }
    }
}
