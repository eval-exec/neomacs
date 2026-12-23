//! Per-face *face-attribute :slant* matrix.
//!

use crate::common::assert_oracle_parity;

#[test]
fn div_face_slant_abbrev_table_name() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'abbrev-table-name :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_blink_matching_paren_offscreen() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'blink-matching-paren-offscreen :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_bold() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'bold :slant)", expect);
}

#[test]
fn div_face_slant_bold_italic() {
    let expect = expect_test::expect![[r#""OK italic""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'bold-italic :slant)", expect);
}

#[test]
fn div_face_slant_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'border :slant)", expect);
}

#[test]
fn div_face_slant_buffer_menu_buffer() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'buffer-menu-buffer :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_button() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'button :slant)", expect);
}

#[test]
fn div_face_slant_child_frame_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'child-frame-border :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_completions_annotations() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-annotations :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_completions_common_part() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-common-part :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_completions_first_difference() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-first-difference :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_completions_group_separator() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-group-separator :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_completions_group_title() {
    let expect = expect_test::expect![[r#""OK italic""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-group-title :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_completions_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-highlight :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_confusingly_reordered() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'confusingly-reordered :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_cursor() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'cursor :slant)", expect);
}

#[test]
fn div_face_slant_default() {
    let expect = expect_test::expect![[r#""OK normal""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'default :slant)", expect);
}

#[test]
fn div_face_slant_eldoc_highlight_function_argument() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'eldoc-highlight-function-argument :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_ampersand() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-ampersand :slant)", expect);
}

#[test]
fn div_face_slant_elisp_binding_variable() {
    let expect = expect_test::expect![[r#""OK italic""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-binding-variable :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_bound_variable() {
    let expect = expect_test::expect![[r#""OK italic""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-bound-variable :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_charset() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-charset :slant)", expect);
}

#[test]
fn div_face_slant_elisp_coding() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-coding :slant)", expect);
}

#[test]
fn div_face_slant_elisp_completion_category() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-completion-category :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_completion_category_definition() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-completion-category-definition :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_condition() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-condition :slant)", expect);
}

#[test]
fn div_face_slant_elisp_constant() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-constant :slant)", expect);
}

#[test]
fn div_face_slant_elisp_defcharset() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-defcharset :slant)", expect);
}

#[test]
fn div_face_slant_elisp_defcoding() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-defcoding :slant)", expect);
}

#[test]
fn div_face_slant_elisp_defface() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-defface :slant)", expect);
}

#[test]
fn div_face_slant_elisp_deficon() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-deficon :slant)", expect);
}

#[test]
fn div_face_slant_elisp_defmacro() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-defmacro :slant)", expect);
}

#[test]
fn div_face_slant_elisp_defoclosure() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defoclosure :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_defun() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-defun :slant)", expect);
}

#[test]
fn div_face_slant_elisp_defvar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-defvar :slant)", expect);
}

#[test]
fn div_face_slant_elisp_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-face :slant)", expect);
}

#[test]
fn div_face_slant_elisp_feature() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-feature :slant)", expect);
}

#[test]
fn div_face_slant_elisp_free_variable() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-free-variable :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_function() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-function :slant)", expect);
}

#[test]
fn div_face_slant_elisp_function_property_declaration() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-function-property-declaration :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_group() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-group :slant)", expect);
}

#[test]
fn div_face_slant_elisp_icon() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-icon :slant)", expect);
}

#[test]
fn div_face_slant_elisp_macro() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-macro :slant)", expect);
}

#[test]
fn div_face_slant_elisp_major_mode_name() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-major-mode-name :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_nnoo_backend() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-nnoo-backend :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_non_local_exit() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-non-local-exit :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_oclosure() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-oclosure :slant)", expect);
}

#[test]
fn div_face_slant_elisp_rx() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-rx :slant)", expect);
}

#[test]
fn div_face_slant_elisp_shadowed_variable() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-shadowed-variable :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_shadowing_variable() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-shadowing-variable :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_shorthand_font_lock_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-shorthand-font-lock-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_slot() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-slot :slant)", expect);
}

#[test]
fn div_face_slant_elisp_special_form() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-special-form :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_special_variable_declaration() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-special-variable-declaration :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_symbol_at_mouse() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-symbol-at-mouse :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_symbol_role() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-symbol-role :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_symbol_role_definition() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-symbol-role-definition :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_theme() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-theme :slant)", expect);
}

#[test]
fn div_face_slant_elisp_thing() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-thing :slant)", expect);
}

#[test]
fn div_face_slant_elisp_throw_tag() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-throw-tag :slant)", expect);
}

#[test]
fn div_face_slant_elisp_type() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-type :slant)", expect);
}

#[test]
fn div_face_slant_elisp_unknown_call() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-unknown-call :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_variable_at_point() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-variable-at-point :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_warning_type() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-warning-type :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_elisp_widget_type() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-widget-type :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_error() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'error :slant)", expect);
}

#[test]
fn div_face_slant_escape_glyph() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'escape-glyph :slant)", expect);
}

#[test]
fn div_face_slant_file_name_shadow() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'file-name-shadow :slant)", expect);
}

#[test]
fn div_face_slant_fill_column_indicator() {
    let expect = expect_test::expect![[r#""OK normal""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'fill-column-indicator :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_fixed_pitch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'fixed-pitch :slant)", expect);
}

#[test]
fn div_face_slant_fixed_pitch_serif() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'fixed-pitch-serif :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_bracket_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-bracket-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_builtin_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-builtin-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_comment_delimiter_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-comment-delimiter-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_comment_face() {
    let expect = expect_test::expect![[r#""OK italic""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-comment-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_constant_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-constant-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_delimiter_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-delimiter-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_doc_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-doc-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_doc_markup_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-doc-markup-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_escape_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-escape-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_function_call_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-function-call-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_function_name_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-function-name-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_keyword_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-keyword-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_misc_punctuation_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-misc-punctuation-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_negation_char_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-negation-char-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_number_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-number-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_operator_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-operator-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_preprocessor_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-preprocessor-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_property_name_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-property-name-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_property_use_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-property-use-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_punctuation_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-punctuation-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_regexp_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-regexp-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_regexp_grouping_backslash() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-regexp-grouping-backslash :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_regexp_grouping_construct() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-regexp-grouping-construct :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_string_face() {
    let expect = expect_test::expect![[r#""OK italic""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-string-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_type_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-type-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_variable_name_face() {
    let expect = expect_test::expect![[r#""OK italic""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-variable-name-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_variable_use_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-variable-use-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_font_lock_warning_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-warning-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_fringe() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'fringe :slant)", expect);
}

#[test]
fn div_face_slant_glyphless_char() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'glyphless-char :slant)", expect);
}

#[test]
fn div_face_slant_header_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'header-line :slant)", expect);
}

#[test]
fn div_face_slant_header_line_active() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'header-line-active :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_header_line_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'header-line-highlight :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_header_line_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'header-line-inactive :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_help_argument_name() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'help-argument-name :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_help_for_help_header() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'help-for-help-header :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_help_key_binding() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'help-key-binding :slant)", expect);
}

#[test]
fn div_face_slant_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'highlight :slant)", expect);
}

#[test]
fn div_face_slant_homoglyph() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'homoglyph :slant)", expect);
}

#[test]
fn div_face_slant_internal_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'internal-border :slant)", expect);
}

#[test]
fn div_face_slant_isearch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'isearch :slant)", expect);
}

#[test]
fn div_face_slant_isearch_fail() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'isearch-fail :slant)", expect);
}

#[test]
fn div_face_slant_isearch_group_1() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'isearch-group-1 :slant)", expect);
}

#[test]
fn div_face_slant_isearch_group_2() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'isearch-group-2 :slant)", expect);
}

#[test]
fn div_face_slant_italic() {
    let expect = expect_test::expect![[r#""OK italic""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'italic :slant)", expect);
}

#[test]
fn div_face_slant_lazy_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'lazy-highlight :slant)", expect);
}

#[test]
fn div_face_slant_line_number() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'line-number :slant)", expect);
}

#[test]
fn div_face_slant_line_number_current_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'line-number-current-line :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_line_number_major_tick() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'line-number-major-tick :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_line_number_minor_tick() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'line-number-minor-tick :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_link() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'link :slant)", expect);
}

#[test]
fn div_face_slant_link_visited() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'link-visited :slant)", expect);
}

#[test]
fn div_face_slant_margin() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'margin :slant)", expect);
}

#[test]
fn div_face_slant_match() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'match :slant)", expect);
}

#[test]
fn div_face_slant_menu() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'menu :slant)", expect);
}

#[test]
fn div_face_slant_minibuffer_nonselected() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'minibuffer-nonselected :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_minibuffer_prompt() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'minibuffer-prompt :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_mode_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'mode-line :slant)", expect);
}

#[test]
fn div_face_slant_mode_line_active() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'mode-line-active :slant)", expect);
}

#[test]
fn div_face_slant_mode_line_buffer_id() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-buffer-id :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_mode_line_emphasis() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-emphasis :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_mode_line_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-highlight :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_mode_line_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-inactive :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_mouse() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'mouse :slant)", expect);
}

#[test]
fn div_face_slant_mouse_drag_and_drop_region() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mouse-drag-and-drop-region :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_next_error() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'next-error :slant)", expect);
}

#[test]
fn div_face_slant_next_error_message() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'next-error-message :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_nobreak_hyphen() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'nobreak-hyphen :slant)", expect);
}

#[test]
fn div_face_slant_nobreak_space() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'nobreak-space :slant)", expect);
}

#[test]
fn div_face_slant_query_replace() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'query-replace :slant)", expect);
}

#[test]
fn div_face_slant_read_multiple_choice_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'read-multiple-choice-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_region() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'region :slant)", expect);
}

#[test]
fn div_face_slant_scroll_bar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'scroll-bar :slant)", expect);
}

#[test]
fn div_face_slant_secondary_selection() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'secondary-selection :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_separator_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'separator-line :slant)", expect);
}

#[test]
fn div_face_slant_shadow() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'shadow :slant)", expect);
}

#[test]
fn div_face_slant_show_paren_match() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'show-paren-match :slant)", expect);
}

#[test]
fn div_face_slant_show_paren_match_expression() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'show-paren-match-expression :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_show_paren_mismatch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'show-paren-mismatch :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_success() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'success :slant)", expect);
}

#[test]
fn div_face_slant_tab_bar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tab-bar :slant)", expect);
}

#[test]
fn div_face_slant_tab_bar_tab() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tab-bar-tab :slant)", expect);
}

#[test]
fn div_face_slant_tab_bar_tab_group_current() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-group-current :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_tab_bar_tab_group_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-group-inactive :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_tab_bar_tab_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-highlight :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_tab_bar_tab_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-inactive :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_tab_bar_tab_ungrouped() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-ungrouped :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_tab_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tab-line :slant)", expect);
}

#[test]
fn div_face_slant_tab_line_active() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tab-line-active :slant)", expect);
}

#[test]
fn div_face_slant_tab_line_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-line-inactive :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_tabulated_list_fake_header() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tabulated-list-fake-header :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_tool_bar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tool-bar :slant)", expect);
}

#[test]
fn div_face_slant_tooltip() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tooltip :slant)", expect);
}

#[test]
fn div_face_slant_trailing_whitespace() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'trailing-whitespace :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_tty_menu_disabled_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tty-menu-disabled-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_tty_menu_enabled_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tty-menu-enabled-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_tty_menu_selected_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tty-menu-selected-face :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_underline() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'underline :slant)", expect);
}

#[test]
fn div_face_slant_variable_pitch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'variable-pitch :slant)", expect);
}

#[test]
fn div_face_slant_variable_pitch_text() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'variable-pitch-text :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_vc_conflict_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-conflict-state :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_vc_edited_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'vc-edited-state :slant)", expect);
}

#[test]
fn div_face_slant_vc_ignored_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'vc-ignored-state :slant)", expect);
}

#[test]
fn div_face_slant_vc_locally_added_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-locally-added-state :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_vc_locked_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'vc-locked-state :slant)", expect);
}

#[test]
fn div_face_slant_vc_missing_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'vc-missing-state :slant)", expect);
}

#[test]
fn div_face_slant_vc_needs_update_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-needs-update-state :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_vc_removed_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'vc-removed-state :slant)", expect);
}

#[test]
fn div_face_slant_vc_state_base() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'vc-state-base :slant)", expect);
}

#[test]
fn div_face_slant_vc_up_to_date_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-up-to-date-state :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_vertical_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'vertical-border :slant)", expect);
}

#[test]
fn div_face_slant_warning() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'warning :slant)", expect);
}

#[test]
fn div_face_slant_window_divider() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'window-divider :slant)", expect);
}

#[test]
fn div_face_slant_window_divider_first_pixel() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'window-divider-first-pixel :slant)",
        expect,
    );
}

#[test]
fn div_face_slant_window_divider_last_pixel() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'window-divider-last-pixel :slant)",
        expect,
    );
}
