#[test]
fn native_vfunc_panics_are_contained_at_the_abi_boundary() {
    assert_eq!(
        super::guard_native_vfunc("test", 41_u32, || panic!("contained")),
        41
    );
}

#[test]
fn preferred_formats_keep_only_shared_layouts_in_exporter_order() {
    use neomacs_display_protocol::{DmaBufFormat, DmaBufImportFormats};
    let Some(api) = super::sys::require_wpe_for_test() else {
        return;
    };
    let ops = api.format_ops.as_ref().expect("WPE formats API");
    let fourcc = u32::from_le_bytes(*b"XR24");
    let import = DmaBufImportFormats::new([0, 7].map(|modifier| DmaBufFormat { fourcc, modifier }));
    // SAFETY: Each builder transfers its reference to the caller. Drop the
    // source before inspecting the result to exercise independent ownership.
    unsafe {
        let builder = (ops.builder_new)(std::ptr::null_mut());
        (ops.builder_append_group)(builder, std::ptr::null_mut(), 0);
        (ops.builder_append_format)(builder, u32::from_le_bytes(*b"AR24"), 7);
        (ops.builder_append_group)(builder, std::ptr::null_mut(), 0);
        for modifier in [9, 7, 0] {
            (ops.builder_append_format)(builder, fourcc, modifier);
        }
        let src = (ops.builder_end)(builder);
        assert!(super::filter_formats(ops, src, &Default::default()).is_null());
        let out = super::filter_formats(ops, src, &import);
        (api.g_object_unref)(src);
        assert!(!out.is_null());
        assert_eq!((ops.get_n_groups)(out), 1);
        assert_eq!((ops.get_format_fourcc)(out, 0, 0), fourcc);
        let mods = super::g_array_u64_slice((ops.get_format_modifiers)(out, 0, 0));
        assert_eq!(mods, &[7, 0]);
        (api.g_object_unref)(out);
    }
}

#[test]
fn g_array_u64_slice_rejects_null_empty_and_misaligned_buffers() {
    use super::sys::GArray;
    use std::ffi::c_char;

    // SAFETY: Each case constructs a valid stack `GArray` or passes null.
    unsafe {
        assert!(super::g_array_u64_slice(std::ptr::null()).is_empty());

        let empty = GArray {
            data: std::ptr::null_mut(),
            len: 0,
        };
        assert!(super::g_array_u64_slice(&empty).is_empty());

        let null_data_nonzero_len = GArray {
            data: std::ptr::null_mut(),
            len: 3,
        };
        assert!(super::g_array_u64_slice(&null_data_nonzero_len).is_empty());

        #[repr(align(8))]
        struct AlignedBytes([u8; 16]);
        let mut buf = AlignedBytes([0; 16]);
        let unaligned_ptr = buf.0.as_mut_ptr().add(1).cast::<c_char>();
        let unaligned = GArray {
            data: unaligned_ptr,
            len: 1,
        };
        assert!(super::g_array_u64_slice(&unaligned).is_empty());

        let mut values = [0x11_u64, 0x22_u64, 0x33_u64];
        let valid = GArray {
            data: values.as_mut_ptr().cast::<c_char>(),
            len: values.len() as u32,
        };
        assert_eq!(super::g_array_u64_slice(&valid), &[0x11, 0x22, 0x33]);
    }
}

#[test]
fn format_builder_guard_unrefs_on_drop_and_transfers_on_finish() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::FormatBuilderGuard;
    use super::sys::{FormatOps, GArray, WPEDRMDevice, WPEToplevel, gpointer, guint};

    static UNREF_CALLS: AtomicUsize = AtomicUsize::new(0);
    static END_CALLS: AtomicUsize = AtomicUsize::new(0);
    static mut FAKE_BUILDER: u8 = 0;
    static mut FAKE_RESULT: u8 = 0;

    unsafe extern "C" fn stub_get_device(_: gpointer) -> *mut WPEDRMDevice {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn stub_get_n_groups(_: gpointer) -> guint {
        0
    }
    unsafe extern "C" fn stub_get_group_usage(_: gpointer, _: guint) -> guint {
        0
    }
    unsafe extern "C" fn stub_get_group_device(_: gpointer, _: guint) -> *mut WPEDRMDevice {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn stub_get_group_n_formats(_: gpointer, _: guint) -> guint {
        0
    }
    unsafe extern "C" fn stub_get_format_fourcc(_: gpointer, _: guint, _: guint) -> u32 {
        0
    }
    unsafe extern "C" fn stub_get_format_modifiers(_: gpointer, _: guint, _: guint) -> *mut GArray {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn fake_builder_new(_: *mut WPEDRMDevice) -> gpointer {
        std::ptr::addr_of_mut!(FAKE_BUILDER).cast()
    }
    unsafe extern "C" fn null_builder_new(_: *mut WPEDRMDevice) -> gpointer {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn stub_append_group(_: gpointer, _: *mut WPEDRMDevice, _: guint) {}
    unsafe extern "C" fn stub_append_format(_: gpointer, _: u32, _: u64) {}
    unsafe extern "C" fn fake_builder_end(_: gpointer) -> gpointer {
        END_CALLS.fetch_add(1, Ordering::SeqCst);
        std::ptr::addr_of_mut!(FAKE_RESULT).cast()
    }
    unsafe extern "C" fn fake_builder_unref(_: gpointer) {
        UNREF_CALLS.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "C" fn stub_changed(_: *mut WPEToplevel) {}

    let ops = FormatOps {
        get_device: stub_get_device,
        get_n_groups: stub_get_n_groups,
        get_group_usage: stub_get_group_usage,
        get_group_device: stub_get_group_device,
        get_group_n_formats: stub_get_group_n_formats,
        get_format_fourcc: stub_get_format_fourcc,
        get_format_modifiers: stub_get_format_modifiers,
        builder_new: fake_builder_new,
        builder_append_group: stub_append_group,
        builder_append_format: stub_append_format,
        builder_end: fake_builder_end,
        builder_unref: fake_builder_unref,
        changed: stub_changed,
    };

    UNREF_CALLS.store(0, Ordering::SeqCst);
    END_CALLS.store(0, Ordering::SeqCst);

    // SAFETY: Fake function pointers never dereference pointers and only update
    // atomic counters.
    unsafe {
        let null_ops = FormatOps {
            builder_new: null_builder_new,
            ..ops
        };
        assert!(FormatBuilderGuard::new(&null_ops, std::ptr::null_mut()).is_none());
        assert_eq!(UNREF_CALLS.load(Ordering::SeqCst), 0);
        assert_eq!(END_CALLS.load(Ordering::SeqCst), 0);

        {
            let _guard =
                FormatBuilderGuard::new(&ops, std::ptr::null_mut()).expect("non-null fake builder");
        }
        assert_eq!(UNREF_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(END_CALLS.load(Ordering::SeqCst), 0);

        let guard =
            FormatBuilderGuard::new(&ops, std::ptr::null_mut()).expect("non-null fake builder");
        let finished = guard.finish();
        assert_eq!(finished, std::ptr::addr_of_mut!(FAKE_RESULT).cast());
        assert_eq!(UNREF_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(END_CALLS.load(Ordering::SeqCst), 1);
    }
}
