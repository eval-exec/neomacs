//! The strings of a drawn mode line: GNU's `display_mode_element` with
//! `mode_line_target == MODE_LINE_DISPLAY`.
use super::mode_line_string::{
    ElementDepth, InheritedProperties, Risk, native_spec, prepare_string,
};
use super::mode_line_target::DisplayTarget;
use super::*;
use neovm_eval::emacs_core::eval::Context;

/// What an element inherits from the elements around it.
#[derive(Clone, Copy)]
pub(super) struct DisplayControls {
    pub(super) properties: InheritedProperties,
    pub(super) risk: Risk,
}

impl DisplayControls {
    pub(super) fn unrestricted(risk: Risk) -> Self {
        Self {
            properties: InheritedProperties::NONE,
            risk,
        }
    }
}

/// Whether GNU's `decode_mode_spec` hands `display_string` a Lisp string or C
/// text for a construct.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PercentText {
    LispString,
    C,
}

impl From<Option<char>> for PercentText {
    fn from(spec: Option<char>) -> Self {
        match spec {
            Some('b' | 'f' | 'm' | 's') => Self::LispString,
            Some(_) | None => Self::C,
        }
    }
}

/// Draws one format string.  Its string has a specpdl root in the enclosing
/// walk; no borrow of it crosses the Lisp that `%M` can run.
struct DisplayAppendDriver<'eval, 'context> {
    eval: &'eval mut Context,
    pctx: &'context ModeLinePercentContext<DisplayTarget>,
    result: &'eval mut ModeLineRendered,
    format: Value,
    codes: Vec<u32>,
    controls: DisplayControls,
    depth: ElementDepth,
    cache: NativeSpecCache,
}

impl PercentAppendDriver for DisplayAppendDriver<'_, '_> {
    type Error = Flow;
    type Width = ModeLineNativeFieldWidth;

    fn code_at(&self, position: CharPos0) -> Option<EmacsChar> {
        self.codes
            .get(position.get())
            .copied()
            .and_then(EmacsChar::from_code)
    }

    fn admit(&mut self) -> Result<AppendAdmission, Flow> {
        Ok(AppendAdmission::Continue)
    }

    fn literal(&mut self, range: CharRange) -> Result<(), Flow> {
        self.result
            .note_string_min_width_calls(self.format, range, self.result.char_len());
        self.result.append_string_char_slice_preserving_props(
            &self.format,
            range.start().get(),
            range.end().get(),
        );
        Ok(())
    }

    fn field(
        &mut self,
        range: CharRange,
        spec: Option<EmacsChar>,
        width: ModeLineNativeFieldWidth,
    ) -> Result<(), Flow> {
        let spec = native_spec(self.eval, self.format, range, spec);
        let action = {
            let command_loop_depth =
                ModeLineCommandDepth::from(self.eval.recursive_command_loop_depth());
            let (obarray, owner, frames, buffers, processes, coding_systems) =
                self.eval.mode_line_inputs_mut();
            let mut access = mode_line_point::Access::Live(frames);
            match PercentText::from(spec) {
                PercentText::LispString => {}
                PercentText::C if spec == Some('M') => {}
                PercentText::C => self.result.note_percent_min_width_call(self.format),
            }
            decode_one_native_spec(
                NativeSpecInputs {
                    vars: VariableView::new(obarray, owner),
                    coding: CodingAccess::Registry(coding_systems),
                    dynamic: &[],
                    buffers,
                    processes,
                    command_loop_depth,
                    pctx: self.pctx,
                    point_access: &mut access,
                    cache: &mut self.cache,
                },
                NativePercentField {
                    value: &self.format,
                    position: range.start(),
                    spec,
                    width,
                },
                self.result,
                &NoModeLineNativeFieldLimit,
            )
        };
        match action {
            NativeSpecAction::Emitted => Ok(()),
            NativeSpecAction::RecurseGlobal => self.global_mode_string(width),
        }
    }
}

impl DisplayAppendDriver<'_, '_> {
    /// `%M`: GNU displays `global-mode-string` as an element of its own, so
    /// its strings keep their identity.
    fn global_mode_string(&mut self, width: ModeLineNativeFieldWidth) -> Result<(), Flow> {
        let global = self
            .pctx
            .resolve_dynamic_symbol("global-mode-string")
            .value(self.eval.variables(), &self.eval.edit.buffers)
            .unwrap_or(Value::NIL);
        self.eval.push_specpdl_root(global);
        let mut element = ModeLineRendered::default();
        mode_line_walk::walk(
            self.eval,
            self.pctx,
            &global,
            &mut element,
            (self.depth.get() + 1).into(),
            self.controls,
            None,
        )?;
        append_mode_line_rendered_segment(self.result, &element, i64::from(width), 0);
        // The element can run Lisp that changes the buffer or this string.
        self.cache = NativeSpecCache::default();
        self.codes = self
            .format
            .as_lisp_string()
            .map_or_else(Vec::new, mode_line_string_char_codes);
        Ok(())
    }
}

pub(super) fn append_display_string(
    eval: &mut Context,
    pctx: &ModeLinePercentContext<DisplayTarget>,
    result: &mut ModeLineRendered,
    value: Value,
    literal: ModeLineLiteral,
    controls: DisplayControls,
    depth: ElementDepth,
) -> Result<(), Flow> {
    let format = prepare_string(eval, value, controls.properties, controls.risk)?;
    eval.push_specpdl_root(format);
    let Some(string) = format.as_lisp_string() else {
        return Ok(());
    };
    match literal {
        ModeLineLiteral::Literal => {
            let range = CharRange::from_start_len(CharPos0::ZERO, CharLen::new(string.schars()));
            result.note_string_min_width_calls(format, range, result.char_len());
            result.append_string_value_preserving_props(&format);
            Ok(())
        }
        ModeLineLiteral::Expand => {
            let codes = mode_line_string_char_codes(string);
            mode_line_append::append_percent_stops(&mut DisplayAppendDriver {
                eval,
                pctx,
                result,
                format,
                codes,
                controls,
                depth,
                cache: NativeSpecCache::default(),
            })
        }
    }
}
