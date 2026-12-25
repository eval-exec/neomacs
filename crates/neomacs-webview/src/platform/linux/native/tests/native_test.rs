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
        assert!(super::filter_formats(src, &Default::default()).is_null());
        let out = super::filter_formats(src, &import);
        (api.g_object_unref)(src);
        assert!(!out.is_null());
        assert_eq!((ops.get_n_groups)(out), 1);
        assert_eq!((ops.get_format_fourcc)(out, 0, 0), fourcc);
        let mods = &*(ops.get_format_modifiers)(out, 0, 0);
        assert_eq!(
            std::slice::from_raw_parts(mods.data.cast::<u64>(), mods.len as usize),
            &[7, 0]
        );
        (api.g_object_unref)(out);
    }
}
