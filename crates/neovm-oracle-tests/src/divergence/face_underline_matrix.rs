//! Per-face *face-attribute :underline* matrix.
//!

use crate::common::assert_oracle_parity;

#[test]
fn div_face_under_abbrev_table_name() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'abbrev-table-name :underline)",
        expect,
    );
}

#[test]
fn div_face_under_blink_matching_paren_offscreen() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'blink-matching-paren-offscreen :underline)",
        expect,
    );
}

#[test]
fn div_face_under_bold() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'bold :underline)", expect);
}

#[test]
fn div_face_under_bold_italic() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'bold-italic :underline)", expect);
}

#[test]
fn div_face_under_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'border :underline)", expect);
}

#[test]
fn div_face_under_buffer_menu_buffer() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'buffer-menu-buffer :underline)",
        expect,
    );
}

#[test]
fn div_face_under_button() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'button :underline)", expect);
}

#[test]
fn div_face_under_child_frame_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'child-frame-border :underline)",
        expect,
    );
}

#[test]
fn div_face_under_completions_annotations() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-annotations :underline)",
        expect,
    );
}

#[test]
fn div_face_under_completions_common_part() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-common-part :underline)",
        expect,
    );
}

#[test]
fn div_face_under_completions_first_difference() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-first-difference :underline)",
        expect,
    );
}

#[test]
fn div_face_under_completions_group_separator() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-group-separator :underline)",
        expect,
    );
}

#[test]
fn div_face_under_completions_group_title() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-group-title :underline)",
        expect,
    );
}

#[test]
fn div_face_under_completions_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-highlight :underline)",
        expect,
    );
}

#[test]
fn div_face_under_confusingly_reordered() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'confusingly-reordered :underline)",
        expect,
    );
}

#[test]
fn div_face_under_cursor() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'cursor :underline)", expect);
}

#[test]
fn div_face_under_default() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'default :underline)", expect);
}

#[test]
fn div_face_under_eldoc_highlight_function_argument() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'eldoc-highlight-function-argument :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_ampersand() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-ampersand :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_binding_variable() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-binding-variable :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_bound_variable() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-bound-variable :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_charset() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-charset :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_coding() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-coding :underline)", expect);
}

#[test]
fn div_face_under_elisp_completion_category() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-completion-category :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_completion_category_definition() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-completion-category-definition :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_condition() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-condition :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_constant() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-constant :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_defcharset() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defcharset :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_defcoding() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defcoding :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_defface() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defface :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_deficon() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-deficon :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_defmacro() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defmacro :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_defoclosure() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defoclosure :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_defun() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-defun :underline)", expect);
}

#[test]
fn div_face_under_elisp_defvar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-defvar :underline)", expect);
}

#[test]
fn div_face_under_elisp_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-face :underline)", expect);
}

#[test]
fn div_face_under_elisp_feature() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-feature :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_free_variable() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-free-variable :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_function() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-function :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_function_property_declaration() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-function-property-declaration :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_group() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-group :underline)", expect);
}

#[test]
fn div_face_under_elisp_icon() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-icon :underline)", expect);
}

#[test]
fn div_face_under_elisp_macro() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-macro :underline)", expect);
}

#[test]
fn div_face_under_elisp_major_mode_name() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-major-mode-name :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_nnoo_backend() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-nnoo-backend :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_non_local_exit() {
    let expect = expect_test::expect![[r#""OK \"red\"""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-non-local-exit :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_oclosure() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-oclosure :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_rx() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-rx :underline)", expect);
}

#[test]
fn div_face_under_elisp_shadowed_variable() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-shadowed-variable :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_shadowing_variable() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-shadowing-variable :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_shorthand_font_lock_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-shorthand-font-lock-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_slot() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-slot :underline)", expect);
}

#[test]
fn div_face_under_elisp_special_form() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-special-form :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_special_variable_declaration() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-special-variable-declaration :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_symbol_at_mouse() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-symbol-at-mouse :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_symbol_role() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-symbol-role :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_symbol_role_definition() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-symbol-role-definition :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_theme() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-theme :underline)", expect);
}

#[test]
fn div_face_under_elisp_thing() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-thing :underline)", expect);
}

#[test]
fn div_face_under_elisp_throw_tag() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-throw-tag :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_type() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-type :underline)", expect);
}

#[test]
fn div_face_under_elisp_unknown_call() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-unknown-call :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_variable_at_point() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-variable-at-point :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_warning_type() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-warning-type :underline)",
        expect,
    );
}

#[test]
fn div_face_under_elisp_widget_type() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-widget-type :underline)",
        expect,
    );
}

#[test]
fn div_face_under_error() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'error :underline)", expect);
}

#[test]
fn div_face_under_escape_glyph() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'escape-glyph :underline)", expect);
}

#[test]
fn div_face_under_file_name_shadow() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'file-name-shadow :underline)",
        expect,
    );
}

#[test]
fn div_face_under_fill_column_indicator() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'fill-column-indicator :underline)",
        expect,
    );
}

#[test]
fn div_face_under_fixed_pitch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'fixed-pitch :underline)", expect);
}

#[test]
fn div_face_under_fixed_pitch_serif() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'fixed-pitch-serif :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_bracket_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-bracket-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_builtin_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-builtin-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_comment_delimiter_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-comment-delimiter-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_comment_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-comment-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_constant_face() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-constant-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_delimiter_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-delimiter-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_doc_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-doc-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_doc_markup_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-doc-markup-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_escape_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-escape-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_function_call_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-function-call-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_function_name_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-function-name-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_keyword_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-keyword-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_misc_punctuation_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-misc-punctuation-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_negation_char_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-negation-char-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_number_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-number-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_operator_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-operator-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_preprocessor_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-preprocessor-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_property_name_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-property-name-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_property_use_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-property-use-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_punctuation_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-punctuation-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_regexp_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-regexp-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_regexp_grouping_backslash() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-regexp-grouping-backslash :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_regexp_grouping_construct() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-regexp-grouping-construct :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_string_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-string-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_type_face() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-type-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_variable_name_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-variable-name-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_variable_use_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-variable-use-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_font_lock_warning_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-warning-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_fringe() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'fringe :underline)", expect);
}

#[test]
fn div_face_under_glyphless_char() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'glyphless-char :underline)",
        expect,
    );
}

#[test]
fn div_face_under_header_line() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'header-line :underline)", expect);
}

#[test]
fn div_face_under_header_line_active() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'header-line-active :underline)",
        expect,
    );
}

#[test]
fn div_face_under_header_line_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'header-line-highlight :underline)",
        expect,
    );
}

#[test]
fn div_face_under_header_line_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'header-line-inactive :underline)",
        expect,
    );
}

#[test]
fn div_face_under_help_argument_name() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'help-argument-name :underline)",
        expect,
    );
}

#[test]
fn div_face_under_help_for_help_header() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'help-for-help-header :underline)",
        expect,
    );
}

#[test]
fn div_face_under_help_key_binding() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'help-key-binding :underline)",
        expect,
    );
}

#[test]
fn div_face_under_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'highlight :underline)", expect);
}

#[test]
fn div_face_under_homoglyph() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'homoglyph :underline)", expect);
}

#[test]
fn div_face_under_internal_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'internal-border :underline)",
        expect,
    );
}

#[test]
fn div_face_under_isearch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'isearch :underline)", expect);
}

#[test]
fn div_face_under_isearch_fail() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'isearch-fail :underline)", expect);
}

#[test]
fn div_face_under_isearch_group_1() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'isearch-group-1 :underline)",
        expect,
    );
}

#[test]
fn div_face_under_isearch_group_2() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'isearch-group-2 :underline)",
        expect,
    );
}

#[test]
fn div_face_under_italic() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'italic :underline)", expect);
}

#[test]
fn div_face_under_lazy_highlight() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'lazy-highlight :underline)",
        expect,
    );
}

#[test]
fn div_face_under_line_number() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'line-number :underline)", expect);
}

#[test]
fn div_face_under_line_number_current_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'line-number-current-line :underline)",
        expect,
    );
}

#[test]
fn div_face_under_line_number_major_tick() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'line-number-major-tick :underline)",
        expect,
    );
}

#[test]
fn div_face_under_line_number_minor_tick() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'line-number-minor-tick :underline)",
        expect,
    );
}

#[test]
fn div_face_under_link() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'link :underline)", expect);
}

#[test]
fn div_face_under_link_visited() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'link-visited :underline)", expect);
}

#[test]
fn div_face_under_margin() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'margin :underline)", expect);
}

#[test]
fn div_face_under_match() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'match :underline)", expect);
}

#[test]
fn div_face_under_menu() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'menu :underline)", expect);
}

#[test]
fn div_face_under_minibuffer_nonselected() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'minibuffer-nonselected :underline)",
        expect,
    );
}

#[test]
fn div_face_under_minibuffer_prompt() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'minibuffer-prompt :underline)",
        expect,
    );
}

#[test]
fn div_face_under_mode_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'mode-line :underline)", expect);
}

#[test]
fn div_face_under_mode_line_active() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-active :underline)",
        expect,
    );
}

#[test]
fn div_face_under_mode_line_buffer_id() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-buffer-id :underline)",
        expect,
    );
}

#[test]
fn div_face_under_mode_line_emphasis() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-emphasis :underline)",
        expect,
    );
}

#[test]
fn div_face_under_mode_line_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-highlight :underline)",
        expect,
    );
}

#[test]
fn div_face_under_mode_line_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-inactive :underline)",
        expect,
    );
}

#[test]
fn div_face_under_mouse() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'mouse :underline)", expect);
}

#[test]
fn div_face_under_mouse_drag_and_drop_region() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mouse-drag-and-drop-region :underline)",
        expect,
    );
}

#[test]
fn div_face_under_next_error() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'next-error :underline)", expect);
}

#[test]
fn div_face_under_next_error_message() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'next-error-message :underline)",
        expect,
    );
}

#[test]
fn div_face_under_nobreak_hyphen() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'nobreak-hyphen :underline)",
        expect,
    );
}

#[test]
fn div_face_under_nobreak_space() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'nobreak-space :underline)",
        expect,
    );
}

#[test]
fn div_face_under_query_replace() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'query-replace :underline)",
        expect,
    );
}

#[test]
fn div_face_under_read_multiple_choice_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'read-multiple-choice-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_region() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'region :underline)", expect);
}

#[test]
fn div_face_under_scroll_bar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'scroll-bar :underline)", expect);
}

#[test]
fn div_face_under_secondary_selection() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'secondary-selection :underline)",
        expect,
    );
}

#[test]
fn div_face_under_separator_line() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'separator-line :underline)",
        expect,
    );
}

#[test]
fn div_face_under_shadow() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'shadow :underline)", expect);
}

#[test]
fn div_face_under_show_paren_match() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'show-paren-match :underline)",
        expect,
    );
}

#[test]
fn div_face_under_show_paren_match_expression() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'show-paren-match-expression :underline)",
        expect,
    );
}

#[test]
fn div_face_under_show_paren_mismatch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'show-paren-mismatch :underline)",
        expect,
    );
}

#[test]
fn div_face_under_success() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'success :underline)", expect);
}

#[test]
fn div_face_under_tab_bar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tab-bar :underline)", expect);
}

#[test]
fn div_face_under_tab_bar_tab() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tab-bar-tab :underline)", expect);
}

#[test]
fn div_face_under_tab_bar_tab_group_current() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-group-current :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tab_bar_tab_group_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-group-inactive :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tab_bar_tab_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-highlight :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tab_bar_tab_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-inactive :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tab_bar_tab_ungrouped() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-ungrouped :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tab_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tab-line :underline)", expect);
}

#[test]
fn div_face_under_tab_line_active() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-line-active :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tab_line_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-line-inactive :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tabulated_list_fake_header() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tabulated-list-fake-header :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tool_bar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tool-bar :underline)", expect);
}

#[test]
fn div_face_under_tooltip() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tooltip :underline)", expect);
}

#[test]
fn div_face_under_trailing_whitespace() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'trailing-whitespace :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tty_menu_disabled_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tty-menu-disabled-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tty_menu_enabled_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tty-menu-enabled-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_tty_menu_selected_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tty-menu-selected-face :underline)",
        expect,
    );
}

#[test]
fn div_face_under_underline() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'underline :underline)", expect);
}

#[test]
fn div_face_under_variable_pitch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'variable-pitch :underline)",
        expect,
    );
}

#[test]
fn div_face_under_variable_pitch_text() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'variable-pitch-text :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vc_conflict_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-conflict-state :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vc_edited_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-edited-state :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vc_ignored_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-ignored-state :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vc_locally_added_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-locally-added-state :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vc_locked_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-locked-state :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vc_missing_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-missing-state :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vc_needs_update_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-needs-update-state :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vc_removed_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-removed-state :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vc_state_base() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-state-base :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vc_up_to_date_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-up-to-date-state :underline)",
        expect,
    );
}

#[test]
fn div_face_under_vertical_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vertical-border :underline)",
        expect,
    );
}

#[test]
fn div_face_under_warning() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'warning :underline)", expect);
}

#[test]
fn div_face_under_window_divider() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'window-divider :underline)",
        expect,
    );
}

#[test]
fn div_face_under_window_divider_first_pixel() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'window-divider-first-pixel :underline)",
        expect,
    );
}

#[test]
fn div_face_under_window_divider_last_pixel() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'window-divider-last-pixel :underline)",
        expect,
    );
}
