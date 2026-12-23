//! Per-face *face-attribute :background* matrix.
//!

use crate::common::assert_oracle_parity;

#[test]
fn div_face_bg_abbrev_table_name() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'abbrev-table-name :background)",
        expect,
    );
}

#[test]
fn div_face_bg_blink_matching_paren_offscreen() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'blink-matching-paren-offscreen :background)",
        expect,
    );
}

#[test]
fn div_face_bg_bold() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'bold :background)", expect);
}

#[test]
fn div_face_bg_bold_italic() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'bold-italic :background)", expect);
}

#[test]
fn div_face_bg_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'border :background)", expect);
}

#[test]
fn div_face_bg_buffer_menu_buffer() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'buffer-menu-buffer :background)",
        expect,
    );
}

#[test]
fn div_face_bg_button() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'button :background)", expect);
}

#[test]
fn div_face_bg_child_frame_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'child-frame-border :background)",
        expect,
    );
}

#[test]
fn div_face_bg_completions_annotations() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-annotations :background)",
        expect,
    );
}

#[test]
fn div_face_bg_completions_common_part() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-common-part :background)",
        expect,
    );
}

#[test]
fn div_face_bg_completions_first_difference() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-first-difference :background)",
        expect,
    );
}

#[test]
fn div_face_bg_completions_group_separator() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-group-separator :background)",
        expect,
    );
}

#[test]
fn div_face_bg_completions_group_title() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-group-title :background)",
        expect,
    );
}

#[test]
fn div_face_bg_completions_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'completions-highlight :background)",
        expect,
    );
}

#[test]
fn div_face_bg_confusingly_reordered() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'confusingly-reordered :background)",
        expect,
    );
}

#[test]
fn div_face_bg_cursor() {
    let expect = expect_test::expect![[r#""OK \"white\"""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'cursor :background)", expect);
}

#[test]
fn div_face_bg_default() {
    let expect = expect_test::expect![[r#""OK \"unspecified-bg\"""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'default :background)", expect);
}

#[test]
fn div_face_bg_eldoc_highlight_function_argument() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'eldoc-highlight-function-argument :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_ampersand() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-ampersand :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_binding_variable() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-binding-variable :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_bound_variable() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-bound-variable :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_charset() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-charset :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_coding() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-coding :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_completion_category() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-completion-category :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_completion_category_definition() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-completion-category-definition :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_condition() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-condition :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_constant() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-constant :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_defcharset() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defcharset :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_defcoding() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defcoding :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_defface() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defface :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_deficon() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-deficon :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_defmacro() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defmacro :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_defoclosure() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defoclosure :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_defun() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-defun :background)", expect);
}

#[test]
fn div_face_bg_elisp_defvar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-defvar :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-face :background)", expect);
}

#[test]
fn div_face_bg_elisp_feature() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-feature :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_free_variable() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-free-variable :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_function() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-function :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_function_property_declaration() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-function-property-declaration :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_group() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-group :background)", expect);
}

#[test]
fn div_face_bg_elisp_icon() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-icon :background)", expect);
}

#[test]
fn div_face_bg_elisp_macro() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-macro :background)", expect);
}

#[test]
fn div_face_bg_elisp_major_mode_name() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-major-mode-name :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_nnoo_backend() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-nnoo-backend :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_non_local_exit() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-non-local-exit :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_oclosure() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-oclosure :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_rx() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-rx :background)", expect);
}

#[test]
fn div_face_bg_elisp_shadowed_variable() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-shadowed-variable :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_shadowing_variable() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-shadowing-variable :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_shorthand_font_lock_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-shorthand-font-lock-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_slot() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-slot :background)", expect);
}

#[test]
fn div_face_bg_elisp_special_form() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-special-form :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_special_variable_declaration() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-special-variable-declaration :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_symbol_at_mouse() {
    let expect = expect_test::expect![[r##""OK \"#00422a\"""##]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-symbol-at-mouse :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_symbol_role() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-symbol-role :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_symbol_role_definition() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-symbol-role-definition :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_theme() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-theme :background)", expect);
}

#[test]
fn div_face_bg_elisp_thing() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-thing :background)", expect);
}

#[test]
fn div_face_bg_elisp_throw_tag() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-throw-tag :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_type() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'elisp-type :background)", expect);
}

#[test]
fn div_face_bg_elisp_unknown_call() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-unknown-call :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_variable_at_point() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-variable-at-point :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_warning_type() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-warning-type :background)",
        expect,
    );
}

#[test]
fn div_face_bg_elisp_widget_type() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'elisp-widget-type :background)",
        expect,
    );
}

#[test]
fn div_face_bg_error() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'error :background)", expect);
}

#[test]
fn div_face_bg_escape_glyph() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'escape-glyph :background)",
        expect,
    );
}

#[test]
fn div_face_bg_file_name_shadow() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'file-name-shadow :background)",
        expect,
    );
}

#[test]
fn div_face_bg_fill_column_indicator() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'fill-column-indicator :background)",
        expect,
    );
}

#[test]
fn div_face_bg_fixed_pitch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'fixed-pitch :background)", expect);
}

#[test]
fn div_face_bg_fixed_pitch_serif() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'fixed-pitch-serif :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_bracket_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-bracket-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_builtin_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-builtin-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_comment_delimiter_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-comment-delimiter-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_comment_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-comment-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_constant_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-constant-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_delimiter_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-delimiter-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_doc_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-doc-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_doc_markup_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-doc-markup-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_escape_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-escape-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_function_call_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-function-call-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_function_name_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-function-name-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_keyword_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-keyword-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_misc_punctuation_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-misc-punctuation-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_negation_char_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-negation-char-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_number_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-number-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_operator_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-operator-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_preprocessor_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-preprocessor-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_property_name_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-property-name-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_property_use_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-property-use-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_punctuation_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-punctuation-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_regexp_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-regexp-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_regexp_grouping_backslash() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-regexp-grouping-backslash :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_regexp_grouping_construct() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-regexp-grouping-construct :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_string_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-string-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_type_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-type-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_variable_name_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-variable-name-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_variable_use_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-variable-use-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_font_lock_warning_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'font-lock-warning-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_fringe() {
    let expect = expect_test::expect![[r#""OK \"gray\"""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'fringe :background)", expect);
}

#[test]
fn div_face_bg_glyphless_char() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'glyphless-char :background)",
        expect,
    );
}

#[test]
fn div_face_bg_header_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'header-line :background)", expect);
}

#[test]
fn div_face_bg_header_line_active() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'header-line-active :background)",
        expect,
    );
}

#[test]
fn div_face_bg_header_line_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'header-line-highlight :background)",
        expect,
    );
}

#[test]
fn div_face_bg_header_line_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'header-line-inactive :background)",
        expect,
    );
}

#[test]
fn div_face_bg_help_argument_name() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'help-argument-name :background)",
        expect,
    );
}

#[test]
fn div_face_bg_help_for_help_header() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'help-for-help-header :background)",
        expect,
    );
}

#[test]
fn div_face_bg_help_key_binding() {
    let expect = expect_test::expect![[r#""OK \"grey90\"""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'help-key-binding :background)",
        expect,
    );
}

#[test]
fn div_face_bg_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'highlight :background)", expect);
}

#[test]
fn div_face_bg_homoglyph() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'homoglyph :background)", expect);
}

#[test]
fn div_face_bg_internal_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'internal-border :background)",
        expect,
    );
}

#[test]
fn div_face_bg_isearch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'isearch :background)", expect);
}

#[test]
fn div_face_bg_isearch_fail() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'isearch-fail :background)",
        expect,
    );
}

#[test]
fn div_face_bg_isearch_group_1() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'isearch-group-1 :background)",
        expect,
    );
}

#[test]
fn div_face_bg_isearch_group_2() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'isearch-group-2 :background)",
        expect,
    );
}

#[test]
fn div_face_bg_italic() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'italic :background)", expect);
}

#[test]
fn div_face_bg_lazy_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'lazy-highlight :background)",
        expect,
    );
}

#[test]
fn div_face_bg_line_number() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'line-number :background)", expect);
}

#[test]
fn div_face_bg_line_number_current_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'line-number-current-line :background)",
        expect,
    );
}

#[test]
fn div_face_bg_line_number_major_tick() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'line-number-major-tick :background)",
        expect,
    );
}

#[test]
fn div_face_bg_line_number_minor_tick() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'line-number-minor-tick :background)",
        expect,
    );
}

#[test]
fn div_face_bg_link() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'link :background)", expect);
}

#[test]
fn div_face_bg_link_visited() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'link-visited :background)",
        expect,
    );
}

#[test]
fn div_face_bg_margin() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'margin :background)", expect);
}

#[test]
fn div_face_bg_match() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'match :background)", expect);
}

#[test]
fn div_face_bg_menu() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'menu :background)", expect);
}

#[test]
fn div_face_bg_minibuffer_nonselected() {
    let expect = expect_test::expect![[r#""OK \"yellow\"""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'minibuffer-nonselected :background)",
        expect,
    );
}

#[test]
fn div_face_bg_minibuffer_prompt() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'minibuffer-prompt :background)",
        expect,
    );
}

#[test]
fn div_face_bg_mode_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'mode-line :background)", expect);
}

#[test]
fn div_face_bg_mode_line_active() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-active :background)",
        expect,
    );
}

#[test]
fn div_face_bg_mode_line_buffer_id() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-buffer-id :background)",
        expect,
    );
}

#[test]
fn div_face_bg_mode_line_emphasis() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-emphasis :background)",
        expect,
    );
}

#[test]
fn div_face_bg_mode_line_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-highlight :background)",
        expect,
    );
}

#[test]
fn div_face_bg_mode_line_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mode-line-inactive :background)",
        expect,
    );
}

#[test]
fn div_face_bg_mouse() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'mouse :background)", expect);
}

#[test]
fn div_face_bg_mouse_drag_and_drop_region() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'mouse-drag-and-drop-region :background)",
        expect,
    );
}

#[test]
fn div_face_bg_next_error() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'next-error :background)", expect);
}

#[test]
fn div_face_bg_next_error_message() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'next-error-message :background)",
        expect,
    );
}

#[test]
fn div_face_bg_nobreak_hyphen() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'nobreak-hyphen :background)",
        expect,
    );
}

#[test]
fn div_face_bg_nobreak_space() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'nobreak-space :background)",
        expect,
    );
}

#[test]
fn div_face_bg_query_replace() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'query-replace :background)",
        expect,
    );
}

#[test]
fn div_face_bg_read_multiple_choice_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'read-multiple-choice-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_region() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'region :background)", expect);
}

#[test]
fn div_face_bg_scroll_bar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'scroll-bar :background)", expect);
}

#[test]
fn div_face_bg_secondary_selection() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'secondary-selection :background)",
        expect,
    );
}

#[test]
fn div_face_bg_separator_line() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'separator-line :background)",
        expect,
    );
}

#[test]
fn div_face_bg_shadow() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'shadow :background)", expect);
}

#[test]
fn div_face_bg_show_paren_match() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'show-paren-match :background)",
        expect,
    );
}

#[test]
fn div_face_bg_show_paren_match_expression() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'show-paren-match-expression :background)",
        expect,
    );
}

#[test]
fn div_face_bg_show_paren_mismatch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'show-paren-mismatch :background)",
        expect,
    );
}

#[test]
fn div_face_bg_success() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'success :background)", expect);
}

#[test]
fn div_face_bg_tab_bar() {
    let expect = expect_test::expect![[r#""OK \"grey\"""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tab-bar :background)", expect);
}

#[test]
fn div_face_bg_tab_bar_tab() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tab-bar-tab :background)", expect);
}

#[test]
fn div_face_bg_tab_bar_tab_group_current() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-group-current :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tab_bar_tab_group_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-group-inactive :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tab_bar_tab_highlight() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-highlight :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tab_bar_tab_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-inactive :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tab_bar_tab_ungrouped() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-bar-tab-ungrouped :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tab_line() {
    let expect = expect_test::expect![[r#""OK \"grey\"""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tab-line :background)", expect);
}

#[test]
fn div_face_bg_tab_line_active() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-line-active :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tab_line_inactive() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tab-line-inactive :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tabulated_list_fake_header() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tabulated-list-fake-header :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tool_bar() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tool-bar :background)", expect);
}

#[test]
fn div_face_bg_tooltip() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'tooltip :background)", expect);
}

#[test]
fn div_face_bg_trailing_whitespace() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'trailing-whitespace :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tty_menu_disabled_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tty-menu-disabled-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tty_menu_enabled_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tty-menu-enabled-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_tty_menu_selected_face() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'tty-menu-selected-face :background)",
        expect,
    );
}

#[test]
fn div_face_bg_underline() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'underline :background)", expect);
}

#[test]
fn div_face_bg_variable_pitch() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'variable-pitch :background)",
        expect,
    );
}

#[test]
fn div_face_bg_variable_pitch_text() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'variable-pitch-text :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vc_conflict_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-conflict-state :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vc_edited_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-edited-state :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vc_ignored_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-ignored-state :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vc_locally_added_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-locally-added-state :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vc_locked_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-locked-state :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vc_missing_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-missing-state :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vc_needs_update_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-needs-update-state :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vc_removed_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-removed-state :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vc_state_base() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-state-base :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vc_up_to_date_state() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vc-up-to-date-state :background)",
        expect,
    );
}

#[test]
fn div_face_bg_vertical_border() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'vertical-border :background)",
        expect,
    );
}

#[test]
fn div_face_bg_warning() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect("(face-attribute 'warning :background)", expect);
}

#[test]
fn div_face_bg_window_divider() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'window-divider :background)",
        expect,
    );
}

#[test]
fn div_face_bg_window_divider_first_pixel() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'window-divider-first-pixel :background)",
        expect,
    );
}

#[test]
fn div_face_bg_window_divider_last_pixel() {
    let expect = expect_test::expect![[r#""OK unspecified""#]];
    crate::common::assert_oracle_parity_expect(
        "(face-attribute 'window-divider-last-pixel :background)",
        expect,
    );
}
