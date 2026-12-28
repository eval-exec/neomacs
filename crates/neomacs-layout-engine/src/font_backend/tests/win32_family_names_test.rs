use super::*;

#[test]
fn zh_cn_windows_matches_english_and_chinese_win32_family_names() {
    // Issue #1536: on Chinese Windows (`zh-CN`), ConvertFontToLOGFONT returns
    // `"霞鹜文楷等宽"` / `"更纱终端书呆黑体-简"`, while user configs request
    // `"LXGW WenKai Mono"` / `"Sarasa Term SC Nerd"`.
    let lxgw = Win32FamilyNames::collect(
        Some("霞鹜文楷等宽"),
        &["LXGW WenKai Mono".to_owned(), "霞鹜文楷等宽".to_owned()],
        &["LXGW WenKai Mono".to_owned(), "霞鹜文楷等宽".to_owned()],
    );
    assert!(lxgw.matches("LXGW WenKai Mono"));
    assert!(lxgw.matches("lxgw wenkai mono"));
    assert!(lxgw.matches("霞鹜文楷等宽"));
    assert!(!lxgw.matches("LXGW WenKai Mono Light"));

    let sarasa = Win32FamilyNames::collect(
        Some("更纱终端书呆黑体-简"),
        &[
            "Sarasa Term SC Nerd".to_owned(),
            "更纱终端书呆黑体-简".to_owned(),
        ],
        &["Sarasa Term SC".to_owned()],
    );
    assert!(sarasa.matches("Sarasa Term SC Nerd"));
    assert!(sarasa.matches("更纱终端书呆黑体-简"));
    assert!(!sarasa.matches("Sarasa Term SC"));
}

#[test]
fn win32_subfamily_boundary_excludes_base_typographic_family() {
    let regular = Win32FamilyNames::collect(
        Some("Microsoft YaHei"),
        &["Microsoft YaHei".to_owned(), "微软雅黑".to_owned()],
        &["Microsoft YaHei".to_owned(), "微软雅黑".to_owned()],
    );
    let light = Win32FamilyNames::collect(
        Some("Microsoft YaHei Light"),
        &[
            "Microsoft YaHei Light".to_owned(),
            "微软雅黑 Light".to_owned(),
        ],
        // Typographic family (name ID 16) is shared with Regular, but Win32
        // family names (name ID 1) are present and must NOT fall back to it.
        &["Microsoft YaHei".to_owned(), "微软雅黑".to_owned()],
    );

    assert!(regular.matches("Microsoft YaHei"));
    assert!(regular.matches("微软雅黑"));
    assert!(!regular.matches("Microsoft YaHei Light"));
    assert!(!regular.matches("微软雅黑 Light"));

    assert!(light.matches("Microsoft YaHei Light"));
    assert!(light.matches("微软雅黑 Light"));
    assert!(!light.matches("Microsoft YaHei"));
    assert!(!light.matches("微软雅黑"));
}

#[test]
fn typographic_fallback_is_used_only_when_win32_names_are_absent() {
    let fallback = Win32FamilyNames::collect(
        None,
        &[],
        &["Custom Sans".to_owned(), "自定义无衬线".to_owned()],
    );
    assert!(fallback.matches("Custom Sans"));
    assert!(fallback.matches("自定义无衬线"));
}

#[test]
fn vertical_and_empty_names_are_ignored() {
    let names = Win32FamilyNames::collect(
        Some("@SimSun"),
        &[
            "".to_owned(),
            "  ".to_owned(),
            "@宋体".to_owned(),
            "SimSun".to_owned(),
            "宋体".to_owned(),
        ],
        &[],
    );
    assert!(!names.matches(""));
    assert!(!names.matches("@SimSun"));
    assert!(!names.matches("@宋体"));
    assert!(names.matches("SimSun"));
    assert!(names.matches("宋体"));
    assert_eq!(names.into_aliases(), vec!["SimSun", "宋体"]);
}

#[test]
fn lf_facesize_truncation_matches_full_and_31_unit_queries() {
    let full = "Super Long Localized Monospace Family Name";
    let truncated = &full[..WIN32_LF_FACESIZE_MAX_UTF16];
    let names = Win32FamilyNames::collect(Some(truncated), &[full.to_owned()], &[]);
    assert!(names.matches(full));
    assert!(names.matches(truncated));

    let mut index = Win32FamilyIndex::default();
    let slot = Win32FaceSlot {
        dw_family_index: 3,
        dw_font_index: 1,
    };
    index.insert(slot, &names);
    assert_eq!(index.slots(full), &[slot]);
    assert_eq!(index.slots(truncated), &[slot]);

    // Two distinct names sharing the same 31-UTF-16-unit GDI `lfFaceName`
    // prefix must produce identical results from `matches` and `slots`.
    let name_one = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcde One";
    let name_two = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcde Two";
    let prefix = &name_one[..WIN32_LF_FACESIZE_MAX_UTF16];
    let face_one = Win32FamilyNames::collect(Some(prefix), &[name_one.to_owned()], &[]);
    let face_two = Win32FamilyNames::collect(Some(prefix), &[name_two.to_owned()], &[]);
    let slot_one = Win32FaceSlot {
        dw_family_index: 4,
        dw_font_index: 0,
    };
    let slot_two = Win32FaceSlot {
        dw_family_index: 5,
        dw_font_index: 0,
    };
    let mut shared_prefix_index = Win32FamilyIndex::default();
    shared_prefix_index.insert(slot_one, &face_one);
    shared_prefix_index.insert(slot_two, &face_two);
    assert!(face_one.matches(name_one) && face_two.matches(name_one));
    assert_eq!(shared_prefix_index.slots(name_one), &[slot_one, slot_two]);
    assert_eq!(shared_prefix_index.slots(name_two), &[slot_one, slot_two]);
    assert_eq!(shared_prefix_index.slots(prefix), &[slot_one, slot_two]);
}

#[test]
fn index_separates_subfamilies_and_deduplicates_slots() {
    let mut index = Win32FamilyIndex::default();
    let regular_slot = Win32FaceSlot {
        dw_family_index: 10,
        dw_font_index: 0,
    };
    let light_slot = Win32FaceSlot {
        dw_family_index: 10,
        dw_font_index: 2,
    };
    let regular = Win32FamilyNames::collect(
        Some("Microsoft YaHei"),
        &["Microsoft YaHei".to_owned(), "微软雅黑".to_owned()],
        &[],
    );
    let light = Win32FamilyNames::collect(
        Some("Microsoft YaHei Light"),
        &[
            "Microsoft YaHei Light".to_owned(),
            "微软雅黑 Light".to_owned(),
        ],
        &[],
    );

    index.insert(regular_slot, &regular);
    index.insert(regular_slot, &regular);
    index.insert(light_slot, &light);

    assert_eq!(index.slots("Microsoft YaHei"), &[regular_slot]);
    assert_eq!(index.slots("微软雅黑"), &[regular_slot]);
    assert_eq!(index.slots("Microsoft YaHei Light"), &[light_slot]);
    assert_eq!(index.slots("微软雅黑 Light"), &[light_slot]);
    assert_eq!(index.slots("Absent Family"), &[]);
}
