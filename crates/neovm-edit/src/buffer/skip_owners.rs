//! Named storage edits that skip before-change.
//!
//! Each module is one [`SkipBeforeChange`] variant. The permit is built with
//! [`ModificationPermit::for_skip`] and is not returned. This file cannot call
//! `raw_mint::minted`.

pub(in crate::buffer) use super::{ModificationPermit, SkipBeforeChange};
pub(in crate::buffer) use crate::buffer::{
    BufferId, BufferManager, BufferManagerMut, EmacsByteRange, TextEditRange,
};
pub(in crate::buffer) use neovm_value::heap_types::LispString;

pub(in crate::buffer) mod code_conversion {
    use super::*;

    fn permit(id: BufferId) -> ModificationPermit {
        ModificationPermit::for_skip(id, SkipBeforeChange::CodeConversionWork)
    }

    impl BufferManager {
        /// Hidden code-conversion work buffer. Hooks stay inhibited for its
        /// whole life, including reuse of the canonical buffer.
        pub fn clear_code_conversion_work(&mut self, id: BufferId) -> Option<()> {
            let permit = permit(id);
            self.replace_contents(&permit, "")
        }

        pub fn replace_code_conversion_work_lisp(
            &mut self,
            id: BufferId,
            text: &LispString,
        ) -> Option<()> {
            let permit = permit(id);
            self.replace_contents_lisp(&permit, text)
        }

        pub fn delete_code_conversion_work_bytes(
            &mut self,
            id: BufferId,
            range: EmacsByteRange,
        ) -> Option<()> {
            let permit = permit(id);
            self.delete_emacs_bytes(&permit, range)
        }

        pub fn insert_code_conversion_work_lisp(
            &mut self,
            id: BufferId,
            text: &LispString,
        ) -> Option<()> {
            let permit = permit(id);
            self.insert_lisp_string_into_buffer(&permit, text)
        }
    }
}

pub(in crate::buffer) mod file_replace {
    use super::*;

    fn permit(id: BufferId) -> ModificationPermit {
        ModificationPermit::for_skip(id, SkipBeforeChange::FileReplace)
    }

    impl BufferManager {
        /// `insert-file-contents` REPLACE when that call already decided not to
        /// signal before-change (`visit` without a user replace).
        pub fn delete_file_replace_unhooked(
            &mut self,
            id: BufferId,
            range: TextEditRange,
        ) -> Option<()> {
            let permit = permit(id);
            self.delete_measured(&permit, range)
        }

        pub fn insert_file_replace_unhooked(
            &mut self,
            id: BufferId,
            text: &LispString,
        ) -> Option<()> {
            let permit = permit(id);
            self.insert_lisp_string_into_buffer(&permit, text)
        }

        /// Zero-copy companion to [`Self::insert_file_replace_unhooked`] for
        /// pre-measured source bytes already in the buffer's multibyte mode.
        pub fn insert_file_replace_unhooked_measured_bytes(
            &mut self,
            id: BufferId,
            bytes: &[u8],
            char_len: crate::buffer::CharLen,
        ) -> Option<()> {
            let permit = permit(id);
            self.insert_measured_emacs_bytes_into_buffer(&permit, bytes, char_len)
        }
    }
}

pub(in crate::buffer) mod prepared_file {
    use super::*;

    fn permit(id: BufferId) -> ModificationPermit {
        ModificationPermit::for_skip(id, SkipBeforeChange::PreparedFile)
    }

    impl BufferManager {
        /// Bytes inserted after file-read preparation. The prepare permit is not
        /// held across decode: the live buffer may have changed, and the decode
        /// target is `Copy`. This continuation writes `id`.
        pub fn insert_prepared_file_storage(
            &mut self,
            id: BufferId,
            text: &LispString,
        ) -> Option<()> {
            let permit = permit(id);
            self.insert_lisp_string_into_buffer(&permit, text)
        }

        /// Zero-copy companion to [`Self::insert_prepared_file_storage`] for
        /// pre-measured source bytes already in the buffer's multibyte mode.
        pub fn insert_prepared_file_measured_bytes(
            &mut self,
            id: BufferId,
            bytes: &[u8],
            char_len: crate::buffer::CharLen,
        ) -> Option<()> {
            let permit = permit(id);
            self.insert_measured_emacs_bytes_into_buffer(&permit, bytes, char_len)
        }
    }

    impl BufferManagerMut<'_> {
        pub fn insert_prepared_file_storage(
            &mut self,
            id: BufferId,
            text: &LispString,
        ) -> Option<()> {
            let permit = permit(id);
            self.insert_lisp_string_into_buffer(&permit, text)
        }

        /// Zero-copy companion to [`Self::insert_prepared_file_storage`] for
        /// pre-measured source bytes already in the buffer's multibyte mode.
        pub fn insert_prepared_file_measured_bytes(
            &mut self,
            id: BufferId,
            bytes: &[u8],
            char_len: crate::buffer::CharLen,
        ) -> Option<()> {
            let permit = permit(id);
            self.insert_measured_emacs_bytes_into_buffer(&permit, bytes, char_len)
        }
    }
}

pub(in crate::buffer) mod auto_coding {
    use super::*;

    fn permit(id: BufferId) -> ModificationPermit {
        ModificationPermit::for_skip(id, SkipBeforeChange::AutoCodingProbe)
    }

    impl BufferManager {
        /// Unwind of the auto-coding probe buffer. GNU moves those bytes into
        /// the gap without a new before-change.
        pub fn delete_auto_coding_probe(
            &mut self,
            id: BufferId,
            range: EmacsByteRange,
        ) -> Option<()> {
            let permit = permit(id);
            self.delete_emacs_bytes(&permit, range)
        }
    }

    impl BufferManagerMut<'_> {
        pub fn delete_auto_coding_probe(
            &mut self,
            id: BufferId,
            range: EmacsByteRange,
        ) -> Option<()> {
            let permit = permit(id);
            self.delete_emacs_bytes(&permit, range)
        }
    }
}

pub(in crate::buffer) mod message_log {
    use super::*;

    fn permit(id: BufferId) -> ModificationPermit {
        ModificationPermit::for_skip(id, SkipBeforeChange::MessageLog)
    }

    impl BufferManager {
        pub fn insert_message_log_text(&mut self, id: BufferId, text: &str) -> Option<()> {
            let permit = permit(id);
            self.insert_text(&permit, text)
        }

        pub fn delete_message_log_measured(
            &mut self,
            id: BufferId,
            range: TextEditRange,
        ) -> Option<()> {
            let permit = permit(id);
            self.delete_measured(&permit, range)
        }

        pub fn insert_message_log_lisp(&mut self, id: BufferId, text: &LispString) -> Option<()> {
            let permit = permit(id);
            self.insert_lisp_string_into_buffer(&permit, text)
        }
    }
}

pub(in crate::buffer) mod echo_area {
    use super::*;

    fn permit(id: BufferId) -> ModificationPermit {
        ModificationPermit::for_skip(id, SkipBeforeChange::EchoArea)
    }

    impl BufferManager {
        pub fn clear_echo_area(&mut self, id: BufferId) -> Option<()> {
            let permit = permit(id);
            self.replace_contents(&permit, "")
        }

        pub fn replace_echo_area_lisp(&mut self, id: BufferId, text: &LispString) -> Option<()> {
            let permit = permit(id);
            self.replace_contents_lisp(&permit, text)
        }
    }
}

pub(in crate::buffer) mod minibuffer {
    use super::*;

    fn permit(id: BufferId) -> ModificationPermit {
        ModificationPermit::for_skip(id, SkipBeforeChange::Minibuffer)
    }

    impl BufferManager {
        pub fn clear_minibuffer_contents(&mut self, id: BufferId) -> Option<()> {
            let permit = permit(id);
            self.replace_contents(&permit, "")
        }
    }

    impl BufferManagerMut<'_> {
        /// Clear `old_range` and insert the minibuffer prompt.
        ///
        /// The permit stays here. The caller applies prompt properties on its
        /// own borrow, then [`Self::insert_minibuffer_initial`], so
        /// rear-nonsticky is set before the initial input. Neither step
        /// receives this permit or `&mut Self` through a callback.
        pub fn install_minibuffer_prompt(
            &mut self,
            id: BufferId,
            old_range: EmacsByteRange,
            prompt: &LispString,
        ) -> Option<crate::buffer::EmacsBytePos> {
            let permit = permit(id);
            if !old_range.is_empty() {
                self.delete_emacs_bytes(&permit, old_range)?;
            }
            self.goto_buffer_emacs_byte_pos(id, crate::buffer::EmacsBytePos::new(0))?;
            crate::emacs_core::editfns::ModificationLease::insert_storage_in_view(
                self, &permit, prompt,
            )?;
            Some(self.get(id)?.full_emacs_byte_range().end())
        }

        /// Insert the minibuffer's initial input after prompt properties.
        pub fn insert_minibuffer_initial(
            &mut self,
            id: BufferId,
            initial: &LispString,
        ) -> Option<()> {
            let permit = permit(id);
            crate::emacs_core::editfns::ModificationLease::insert_storage_in_view(
                self, &permit, initial,
            )
        }
    }
}

pub(in crate::buffer) mod process_status {
    use super::*;

    impl BufferManager {
        /// Process status text in the process buffer. Output (as opposed to a
        /// status line) still runs before-change at the call site.
        ///
        /// GNU `Finternal_default_process_sentinel` (`src/process.c:7994-8000`)
        /// uses plain `insert_string`/`Finsert` (NOT `insert_before_markers`)
        /// and then explicitly advances only `p->mark`, leaving other markers
        /// (such as a shared-buffer `:stderr` pipe's `process-mark`) in place.
        pub fn insert_process_status(&mut self, id: BufferId, text: &str) -> Option<()> {
            let permit = ModificationPermit::for_skip(id, SkipBeforeChange::ProcessStatus);
            self.insert_text(&permit, text)
        }
    }
}

pub(in crate::buffer) mod call_process {
    use super::*;

    impl BufferManager {
        /// `call-process-region` DELETE. The region was already copied out.
        pub fn delete_call_process_region(
            &mut self,
            id: BufferId,
            range: EmacsByteRange,
        ) -> Option<()> {
            let permit = ModificationPermit::for_skip(id, SkipBeforeChange::CallProcess);
            self.delete_emacs_bytes(&permit, range)
        }
    }
}

pub(in crate::buffer) mod hook_inhibited {
    use super::*;

    impl BufferManager {
        /// Scratch buffer created with hook inhibition for `treesit-parse-string`.
        pub fn insert_hook_inhibited_lisp(
            &mut self,
            id: BufferId,
            text: &LispString,
        ) -> Option<()> {
            let permit = ModificationPermit::for_skip(id, SkipBeforeChange::HookInhibited);
            self.insert_lisp_string_into_buffer(&permit, text)
        }
    }
}

pub(in crate::buffer) mod replace_match {
    use super::*;

    impl BufferManager {
        /// `replace-match` arm that did not come from `PendingTextEdit::prepare`.
        pub fn replace_match_continuation(
            &mut self,
            id: BufferId,
            range: TextEditRange,
            text: &LispString,
        ) -> Option<crate::buffer::TextExtent> {
            let permit = ModificationPermit::for_skip(id, SkipBeforeChange::ReplaceMatch);
            self.replace_measured(&permit, range, text)
        }
    }
}

pub(in crate::buffer) mod print_output {
    use super::*;

    fn permit(id: BufferId) -> ModificationPermit {
        ModificationPermit::for_skip(id, SkipBeforeChange::PrintOutput)
    }

    impl BufferManager {
        /// `terpri` into a buffer. The print target is not a user edit.
        pub fn insert_print_newline(&mut self, id: BufferId) -> Option<()> {
            let permit = permit(id);
            self.insert_text(&permit, "\n")
        }

        /// `write-char` into a buffer.
        pub fn insert_print_char(&mut self, id: BufferId, text: &LispString) -> Option<()> {
            let permit = permit(id);
            self.insert_lisp_string_into_buffer(&permit, text)
        }
    }
}

pub(in crate::buffer) mod multibyte_conversion {
    use super::*;

    impl BufferManager {
        /// `set-buffer-multibyte` rewrites storage after it has remapped markers.
        pub fn replace_multibyte_conversion_storage(
            &mut self,
            id: BufferId,
            text: &LispString,
            text_props: crate::buffer::text_props::TextPropertyTable,
        ) -> Option<()> {
            let permit = ModificationPermit::for_skip(id, SkipBeforeChange::MultibyteConversion);
            self.get_mut(permit.buffer_id())?
                .replace_lisp_string_with_text_props(text, text_props);
            Some(())
        }
    }
}

pub(in crate::buffer) mod coding_continuation {
    use super::*;

    fn permit(id: BufferId) -> ModificationPermit {
        ModificationPermit::for_skip(id, SkipBeforeChange::CodingContinuation)
    }

    impl BufferManagerMut<'_> {
        pub fn delete_coding_continuation(
            &mut self,
            id: BufferId,
            range: TextEditRange,
        ) -> Option<()> {
            let permit = permit(id);
            self.delete_measured(&permit, range)
        }

        pub fn replace_coding_continuation(
            &mut self,
            id: BufferId,
            range: EmacsByteRange,
            text: &LispString,
        ) -> Option<()> {
            let permit = permit(id);
            self.replace_emacs_bytes(&permit, range, text)
        }
    }
}

pub(in crate::buffer) mod buffer_reset {
    use super::*;

    pub(in crate::buffer) fn clear(manager: &mut BufferManager, id: BufferId) -> Option<()> {
        let permit = ModificationPermit::for_skip(id, SkipBeforeChange::BufferReset);
        let buf = manager.get_mut(permit.buffer_id())?;
        buf.widen();
        let len = buf.total_emacs_byte_len().get();
        if len > 0 {
            buf.delete_emacs_byte_range(crate::buffer::EmacsByteRange::new(
                crate::buffer::EmacsBytePos::ZERO,
                crate::buffer::EmacsBytePos::new(len),
            ));
        }
        buf.goto_emacs_byte_pos(crate::buffer::EmacsBytePos::ZERO);
        Some(())
    }
}
