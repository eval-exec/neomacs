//! The crate's one conversion from a C function's address to a typed Rust
//! function pointer.
//!
//! A C interface hands some callbacks over as bare addresses: `sigaction`
//! names its handler as an integer by ABI, and `dlsym` returns `void *`.
//! There is no safe route from either to a function pointer. Keeping the
//! conversion here means the transmute ratchet
//! (`architecture_transmute_guard_test`) sees one audited site for every
//! caller, and each caller states the exact callback type it expects.

/// A function-pointer type a C address may be converted to.
///
/// # Safety
/// Implement only for `extern "C"` function-pointer types. The associated
/// constant, evaluated when [`from_address`] is monomorphized, proves the
/// type is pointer-sized, so a wrong implementation fails the build instead
/// of taking a panic branch (some callers run in signal context).
pub(crate) unsafe trait ForeignFnAbi: Copy {
    const POINTER_SIZED: () = assert!(std::mem::size_of::<Self>() == std::mem::size_of::<usize>());
}

/// The function of type `T` at ADDRESS.
///
/// # Safety
/// ADDRESS is the address of a live function whose ABI and signature are
/// exactly `T`.
#[inline(always)]
pub(crate) unsafe fn from_address<T: ForeignFnAbi>(address: usize) -> T {
    let () = T::POINTER_SIZED;
    // SAFETY: the caller fixes `T` as the function's exact type; the constant
    // above has proved `T` is pointer-sized where this is monomorphized, so
    // the read names exactly those bits.
    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

/// The C function NAME as `T`, looked up in the process's global symbol
/// scope (`dlsym (RTLD_DEFAULT, NAME)`), or `None` when no loaded image
/// defines it (an older OS release).
///
/// # Safety
/// Every definition of NAME the process can load has exactly the type `T`.
#[cfg(target_os = "macos")]
pub(crate) unsafe fn dlsym_default<T: ForeignFnAbi>(name: &std::ffi::CStr) -> Option<T> {
    // SAFETY: `dlsym` on `RTLD_DEFAULT` with a NUL-terminated symbol name
    // returns null when the symbol is absent.
    let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    // SAFETY: a non-null `dlsym` result is the address of NAME, whose type
    // the caller fixes as `T`.
    (!symbol.is_null()).then(|| unsafe { from_address::<T>(symbol as usize) })
}
