//! GNU's `display_min_width` (src/xdisp.c) for one drawn mode line.
//!
//! `display_mode_element` draws a mode line with one `display_string` call
//! after another, and a `min-width` run stays open across those calls.  The
//! formatter is the last place that still sees the calls, so it records where
//! each one would run `display_min_width` and pads the finished text.
use super::*;

/// A `(min-width (WIDTH))` display spec.  GNU tells runs apart with `EQ` on
/// the `(WIDTH)` list.
#[derive(Clone, Copy, Debug)]
struct MinWidthSpec {
    width: Value,
    columns: f64,
}

impl MinWidthSpec {
    fn new(width: Value) -> Self {
        Self {
            width,
            columns: mode_line_display_width_chars(width).unwrap_or(0.0),
        }
    }

    fn is(self, width: Option<Value>) -> bool {
        width.is_some_and(|width| eq_value(&self.width, &width))
    }

    /// The columns still missing after a run of DRAWN columns.  GNU truncates
    /// the difference, not the width.
    fn missing_columns(self, drawn: usize) -> usize {
        (self.columns - drawn as f64).max(0.0) as usize
    }
}

/// How many glyphs `produce_stretch_glyph` makes for a stretch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StretchGlyphs {
    /// A space for each column, on a terminal.
    PerColumn,
    /// One stretch glyph, on a window system.
    One,
}

/// What `display_string` was drawing when it called `display_min_width`.
#[derive(Clone, Copy, Debug)]
enum MinWidthCaller {
    /// This Lisp string.  The stretch glyph gets it as its object.
    LispString(Value),
    /// The text of a `%` construct.  `display_mode_element` afterwards names
    /// the format string on as many glyphs as the text has, counted from the
    /// stretch.
    PercentConstruct,
}

/// One `display_min_width` call.
#[derive(Clone, Copy, Debug)]
pub(super) struct MinWidthCall {
    output_start: usize,
    position: CharPos0,
    spec: Option<MinWidthSpec>,
    /// The width that `display_min_width` compares with the open run: the one
    /// at position 0 for a call at position 0, else the one before POSITION.
    compared: Option<Value>,
    caller: MinWidthCaller,
}

impl PartialEq for MinWidthCall {
    fn eq(&self, other: &Self) -> bool {
        let bits = |value: Option<Value>| value.map(|value| value.bits());
        self.output_start == other.output_start
            && self.position == other.position
            && bits(self.spec.map(|spec| spec.width)) == bits(other.spec.map(|spec| spec.width))
            && bits(self.compared) == bits(other.compared)
    }
}

impl MinWidthCall {
    fn ends(&self, open: MinWidthSpec) -> bool {
        if open.is(self.spec.map(|spec| spec.width)) {
            return false;
        }
        let compared = open.is(self.compared);
        if self.position == CharPos0::ZERO {
            !compared
        } else {
            compared
        }
    }

    /// The run this call opens.  A string opens one only at its beginning.
    fn opens(&self, open: Option<MinWidthSpec>) -> Option<MinWidthSpec> {
        let spec = self.spec?;
        let same = match (open, self.compared) {
            (Some(open), compared) => open.is(compared),
            (None, compared) => compared.is_none(),
        };
        (self.position == CharPos0::ZERO && !same).then_some(spec)
    }

    pub(super) fn before(&self, output_end: usize) -> bool {
        self.output_start < output_end
    }

    pub(super) fn shifted(self, offset: usize) -> Self {
        Self {
            output_start: self.output_start.saturating_add(offset),
            ..self
        }
    }

    pub(super) fn visit_roots(&self, mut visit: impl FnMut(Value)) {
        if let Some(spec) = self.spec {
            visit(spec.width);
        }
        if let Some(width) = self.compared {
            visit(width);
        }
        match self.caller {
            MinWidthCaller::LispString(string) => visit(string),
            MinWidthCaller::PercentConstruct => {}
        }
    }
}

/// GNU's `get_display_property (POSITION, Qmin_width, STRING)`.
fn min_width_at(properties: &TextPropertyTable, position: CharPos0) -> Option<Value> {
    use neovm_eval::emacs_core::eval::data::display_spec::{
        DisplayPropertySpecs, display_min_width_spec,
    };
    let display = properties.get_property_at_char_pos(position, Value::symbol("display"))?;
    let mut found = None;
    DisplayPropertySpecs::of(display).for_each(|spec| {
        found = display_min_width_spec(spec).map(|spec| spec.width_spec());
        if found.is_some() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    found
}

impl ModeLineRendered {
    fn record_min_width_call(&mut self, call: MinWidthCall) {
        call.visit_roots(|value| self.pin_value(value));
        self.min_width_calls.push(call);
    }

    /// Note the stops of `handle_display_prop` in RANGE of SOURCE, whose
    /// characters begin at OUTPUT_START.
    pub(super) fn note_string_min_width_calls(
        &mut self,
        source: Value,
        range: CharRange,
        output_start: usize,
    ) {
        if range.is_empty() || !source.is_string() {
            return;
        }
        let display = Value::symbol("display");
        let plain = MinWidthCall {
            output_start,
            position: range.start(),
            spec: None,
            compared: None,
            caller: MinWidthCaller::LispString(source),
        };
        let calls = with_mode_line_string_properties(source, |properties| {
            if !properties.has_property_anywhere(display) {
                return vec![plain];
            }
            let mut calls = Vec::new();
            let mut position = range.start();
            while position < range.end() {
                let compared = position.get().checked_sub(1).unwrap_or_default();
                calls.push(MinWidthCall {
                    output_start: output_start + (position.get() - range.start().get()),
                    position,
                    spec: min_width_at(properties, position).map(MinWidthSpec::new),
                    compared: min_width_at(properties, CharPos0::new(compared)),
                    ..plain
                });
                position =
                    properties.next_watched_property_change(position, range.end(), &[display]);
            }
            calls
        })
        .unwrap_or_else(|| vec![plain]);
        for call in calls {
            self.record_min_width_call(call);
        }
    }

    /// Note the call for a `%` construct of FORMAT that expands to C text.
    /// `display_string` looks only for a plain `(min-width (WIDTH))` value, on
    /// the first character of FORMAT.
    pub(super) fn note_percent_min_width_call(&mut self, format: Value) {
        let call = with_mode_line_string_properties(format, |properties| {
            let display =
                properties.get_property_at_char_pos(CharPos0::ZERO, Value::symbol("display"))?;
            let width =
                neovm_value::symbol::plist_core::plist_get(display, &Value::symbol("min-width"))?;
            Some(MinWidthCall {
                output_start: 0,
                position: CharPos0::ZERO,
                spec: width.is_cons().then(|| MinWidthSpec::new(width)),
                compared: min_width_at(properties, CharPos0::ZERO),
                caller: MinWidthCaller::PercentConstruct,
            })
        })
        .flatten();
        if let Some(call) = call {
            self.record_min_width_call(call.shifted(self.char_len()));
        }
    }

    /// Run the noted calls over the finished text.
    pub(super) fn realize_min_width_calls(&mut self, stretch: StretchGlyphs) {
        let calls = std::mem::take(&mut self.min_width_calls);
        if calls.iter().all(|call| call.spec.is_none()) {
            return;
        }
        let mut open: Option<(MinWidthSpec, usize)> = None;
        let mut inserted = 0usize;
        for call in calls {
            let mut at = call.output_start.saturating_add(inserted);
            if let Some((spec, start)) = open
                && call.ends(spec)
            {
                let columns = spec.missing_columns(at.saturating_sub(start));
                self.insert_min_width_stretch(at, columns, call.caller, stretch);
                inserted += columns;
                at += columns;
                open = None;
            }
            if let Some(spec) = call.opens(open.map(|(spec, _)| spec)) {
                open = Some((spec, at));
            }
        }
    }

    /// The character position that the stretch glyph at AT takes over.  GNU
    /// leaves `it->position` at the last character drawn before it, and at 0
    /// after C text.
    fn position_drawn_before(&self, at: usize) -> usize {
        self.source_spans
            .iter()
            .find(|span| span.output_start < at && at <= span.output_end)
            .map_or(0, |span| match span.mapping {
                ModeLineSourceMapping::Consecutive => span
                    .mapping
                    .source_position(span.source_start, at - 1 - span.output_start),
                ModeLineSourceMapping::Fixed => 0,
            })
    }

    fn insert_min_width_stretch(
        &mut self,
        at: usize,
        columns: usize,
        caller: MinWidthCaller,
        glyphs: StretchGlyphs,
    ) {
        if columns == 0 {
            return;
        }
        let at = at.min(self.text.len());
        // `handle_face_prop` runs before `handle_display_prop`, so the stretch
        // has the face of the text that ends the run.
        let properties = self
            .text_props
            .get_properties_ordered_at_char_pos(CharPos0::new(at));
        let stretch = match caller {
            MinWidthCaller::LispString(source) => Some(ModeLineDisplaySourceSpan {
                output_start: at,
                output_end: at + columns,
                source,
                source_start: self.position_drawn_before(at),
                mapping: ModeLineSourceMapping::Fixed,
            }),
            MinWidthCaller::PercentConstruct => None,
        };
        self.text
            .splice(at..at, std::iter::repeat_n(' ' as u32, columns));
        self.text_props
            .adjust_for_insert_at_char_pos(CharPos0::new(at), CharLen::new(columns));
        // `put_property_in_char_range` prepends, so reversed source order
        // leaves the stretch in the source's own order.
        for &(name, value) in properties.iter().rev() {
            // The stretch is not itself another display run.
            if !name.is_bare_symbol_named("display") {
                self.text_props.put_property_in_char_range(
                    display_char_range(at, at + columns),
                    name,
                    value,
                );
            }
        }

        let mut spans = Vec::with_capacity(self.source_spans.len() + 2);
        let mut stretch = stretch;
        for span in std::mem::take(&mut self.source_spans) {
            if span.output_end <= at {
                spans.push(span);
                continue;
            }
            if span.output_start < at {
                spans.push(ModeLineDisplaySourceSpan {
                    output_end: at,
                    ..span
                });
            }
            spans.extend(stretch.take());
            spans.push(if span.output_start < at {
                ModeLineDisplaySourceSpan {
                    output_start: at + columns,
                    output_end: span.output_end + columns,
                    source_start: span
                        .mapping
                        .source_position(span.source_start, at - span.output_start),
                    ..span
                }
            } else if span.output_start == at && matches!(caller, MinWidthCaller::PercentConstruct)
            {
                // The name lands on as many glyphs as the text has.
                match glyphs {
                    StretchGlyphs::PerColumn => span,
                    StretchGlyphs::One => ModeLineDisplaySourceSpan {
                        output_end: span.output_end + columns - 1,
                        ..span
                    },
                }
            } else {
                span.shifted_output(columns)
            });
        }
        spans.extend(stretch);
        self.source_spans = spans;
        self.pin_properties();
    }
}
