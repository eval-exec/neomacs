//! Coding oracle parity tests.

mod advanced;
mod alias_conversion_hooks;
mod basic;
mod category_vars_parity;
mod codec_edge_parity;
mod ctext_extensions;
mod decode_multibyte;
mod default_char;
mod definition_publication;
mod detection_state;
mod emacs_mule_charset;
mod emacs_mule_charset_matrix;
mod emacs_mule_composition;
mod emacs_mule_composition_matrix;
mod emacs_mule_physical_id;
mod emacs_mule_translation;
mod emacs_mule_translation_r2;
mod emacs_mule_translation_r3;
mod eol_decode_matrix;
mod file_gap_shortcut_scope;
mod file_postread_destination;
mod file_postread_review;
mod file_read_empty_rollback;
mod file_read_preparation;
mod file_utf8_carry_semantics;
mod find_coding_systems;
mod metadata;
mod null_detection;
mod plist_followup_controls;
mod plist_identity;
mod process_decode_context;
mod registry_identity;
mod sjis_big5_char;
mod string;
mod string_advanced;
mod system_comprehensive;
mod system_put_advanced;
mod textprop_strict_edge_semantics;
mod translation_tables;
mod unibyte_destination;
mod utf8_invalid_sequences;
mod utf8_test_availability_semantics;

#[cfg(test)]
#[path = "tests/prepared_mule.rs"]
mod prepared_mule;

mod conversion_hook_calls;
mod detection_identity;
