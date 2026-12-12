//! Named storage edits that skip before-change.
//!
//! Each function is one reason. The permit is sealed here and is not
//! returned. A caller cannot mint a permit for an arbitrary buffer and pass
//! it to `insert_text`. These owners are allowlisted assertions of a skip
//! reason, not proof that `prepare_to_modify_buffer` ran.

use super::super::{BufferManagerMut, ModificationPermit};
use super::{BufferId, BufferManager};
use crate::buffer::{EmacsByteRange, TextEditRange, TextExtent};
use neovm_value::heap_types::LispString;

fn seal(id: BufferId) -> ModificationPermit {
    ModificationPermit::minted(id)
}

impl BufferManager {
    /// Hidden code-conversion work buffer. Hooks stay inhibited for its
    /// whole life, including reuse of the canonical buffer.
    pub fn clear_code_conversion_work(&mut self, id: BufferId) -> Option<()> {
        let permit = seal(id);
        self.replace_contents(&permit, "")
    }

    pub fn replace_code_conversion_work_lisp(
        &mut self,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        let permit = seal(id);
        self.replace_contents_lisp(&permit, text)
    }

    pub fn delete_code_conversion_work_bytes(
        &mut self,
        id: BufferId,
        range: EmacsByteRange,
    ) -> Option<()> {
        let permit = seal(id);
        self.delete_emacs_bytes(&permit, range)
    }

    pub fn insert_code_conversion_work_lisp(
        &mut self,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        let permit = seal(id);
        self.insert_lisp_string_into_buffer(&permit, text)
    }

    /// `insert-file-contents` REPLACE when that call already decided not to
    /// signal before-change (`visit` without a user replace).
    pub fn delete_file_replace_unhooked(
        &mut self,
        id: BufferId,
        range: TextEditRange,
    ) -> Option<()> {
        let permit = seal(id);
        self.delete_measured(&permit, range)
    }

    pub fn insert_file_replace_unhooked(&mut self, id: BufferId, text: &LispString) -> Option<()> {
        let permit = seal(id);
        self.insert_lisp_string_into_buffer(&permit, text)
    }

    /// Bytes inserted after file-read preparation. The prepare permit is not
    /// held across decode: the live buffer may have changed, and the decode
    /// target is `Copy`. This continuation writes `id`.
    pub fn insert_prepared_file_storage(&mut self, id: BufferId, text: &LispString) -> Option<()> {
        let permit = seal(id);
        self.insert_lisp_string_into_buffer(&permit, text)
    }

    /// Unwind of the auto-coding probe buffer. GNU moves those bytes into
    /// the gap without a new before-change.
    pub fn delete_auto_coding_probe(&mut self, id: BufferId, range: EmacsByteRange) -> Option<()> {
        let permit = seal(id);
        self.delete_emacs_bytes(&permit, range)
    }

    pub fn insert_message_log_text(&mut self, id: BufferId, text: &str) -> Option<()> {
        let permit = seal(id);
        self.insert_text(&permit, text)
    }

    pub fn delete_message_log_measured(
        &mut self,
        id: BufferId,
        range: TextEditRange,
    ) -> Option<()> {
        let permit = seal(id);
        self.delete_measured(&permit, range)
    }

    pub fn insert_message_log_lisp(&mut self, id: BufferId, text: &LispString) -> Option<()> {
        let permit = seal(id);
        self.insert_lisp_string_into_buffer(&permit, text)
    }

    pub fn clear_echo_area(&mut self, id: BufferId) -> Option<()> {
        let permit = seal(id);
        self.replace_contents(&permit, "")
    }

    pub fn replace_echo_area_lisp(&mut self, id: BufferId, text: &LispString) -> Option<()> {
        let permit = seal(id);
        self.replace_contents_lisp(&permit, text)
    }

    pub fn clear_minibuffer_contents(&mut self, id: BufferId) -> Option<()> {
        let permit = seal(id);
        self.replace_contents(&permit, "")
    }

    /// Process status text in the process buffer. Output (as opposed to a
    /// status line) still runs before-change at the call site.
    pub fn insert_process_status_before_markers(&mut self, id: BufferId, text: &str) -> Option<()> {
        let permit = seal(id);
        self.insert_text_before_markers(&permit, text)
    }

    /// `call-process-region` DELETE. The region was already copied out.
    pub fn delete_call_process_region(
        &mut self,
        id: BufferId,
        range: EmacsByteRange,
    ) -> Option<()> {
        let permit = seal(id);
        self.delete_emacs_bytes(&permit, range)
    }

    /// Scratch buffer created with hook inhibition for `treesit-parse-string`.
    pub fn insert_hook_inhibited_lisp(&mut self, id: BufferId, text: &LispString) -> Option<()> {
        let permit = seal(id);
        self.insert_lisp_string_into_buffer(&permit, text)
    }

    /// `replace-match` arm that did not come from `PendingTextEdit::prepare`.
    pub fn replace_match_continuation(
        &mut self,
        id: BufferId,
        range: TextEditRange,
        text: &LispString,
    ) -> Option<TextExtent> {
        let permit = seal(id);
        self.replace_measured(&permit, range, text)
    }

    /// `terpri` into a buffer. The print target is not a user edit.
    pub fn insert_print_newline(&mut self, id: BufferId) -> Option<()> {
        let permit = seal(id);
        self.insert_text(&permit, "\n")
    }

    /// `write-char` into a buffer.
    pub fn insert_print_char(&mut self, id: BufferId, text: &LispString) -> Option<()> {
        let permit = seal(id);
        self.insert_lisp_string_into_buffer(&permit, text)
    }

    /// `set-buffer-multibyte` rewrites storage after it has remapped markers.
    /// The raw buffer mutator stays crate-private; this is the door.
    pub fn replace_multibyte_conversion_storage(
        &mut self,
        id: BufferId,
        text: &LispString,
        text_props: crate::buffer::text_props::TextPropertyTable,
    ) -> Option<()> {
        self.get_mut(id)?
            .replace_lisp_string_with_text_props(text, text_props);
        Some(())
    }
}

impl BufferManagerMut<'_> {
    /// Minibuffer prompt install. Several inserts share one seal; the permit
    /// cannot outlive this callback.
    pub fn with_minibuffer_install_edit<R>(
        &mut self,
        id: BufferId,
        body: impl FnOnce(&mut Self, &ModificationPermit) -> R,
    ) -> R {
        let permit = seal(id);
        body(self, &permit)
    }

    pub fn insert_prepared_file_storage(&mut self, id: BufferId, text: &LispString) -> Option<()> {
        let permit = seal(id);
        self.insert_lisp_string_into_buffer(&permit, text)
    }

    pub fn delete_coding_continuation(&mut self, id: BufferId, range: TextEditRange) -> Option<()> {
        let permit = seal(id);
        self.delete_measured(&permit, range)
    }

    pub fn replace_coding_continuation(
        &mut self,
        id: BufferId,
        range: EmacsByteRange,
        text: &LispString,
    ) -> Option<()> {
        let permit = seal(id);
        self.replace_emacs_bytes(&permit, range, text)
    }

    pub fn delete_auto_coding_probe(&mut self, id: BufferId, range: EmacsByteRange) -> Option<()> {
        let permit = seal(id);
        self.delete_emacs_bytes(&permit, range)
    }
}
