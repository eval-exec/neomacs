use super::*;
use crate::buffer_source::consumption::{BufferSourceConsumedItem, BufferSourceConsumptionState};
use crate::buffer_source::text_source::{BufferTextCursorItem, BufferTextSourceCursor};
use crate::display_item::{
    BufferDisplayReplacementSource, DisplayGlyphless, DisplayImageItem, DisplayItem,
    DisplayItemFaceOverlay, DisplayItemKind, DisplayLength, DisplayMediaReplacement,
    DisplaySourceId, DisplaySourceMappedFaceRun, DisplaySourceMappedText, DisplaySourcePosition,
    DisplayStretch, DisplayStretchWidth, DisplayTextRun, GlyphlessMethod, RenderFaceRef,
    SourceSpan,
};
use crate::display_property::DisplayReplacementProperty;
use crate::display_source::{DisplaySourceResumeCursor, DisplaySourceTextPosition};
use crate::neovm_bridge::{LayoutBufferSnapshot, LayoutBufferView};
use neomacs_display_protocol::types::FaceId;
use neovm_core::buffer::{BufferId, CharPos0, EmacsBytePos, EmacsByteRange};
use neovm_core::emacs_core::emacs_char::{EmacsChar, MAX_5_BYTE_CHAR};
use neovm_core::emacs_core::value::StringTextPropertyRun;
use neovm_core::emacs_core::{Context, Value};
use neovm_core::heap_types::LispString;

fn preserved_overlay_serial(raw: u64) -> neovm_core::heap_types::OverlaySerialSource {
    use neovm_core::heap_types::{OverlaySerial, OverlaySerialSource};
    OverlaySerialSource::Preserved(
        OverlaySerial::from_u64(raw).expect("test overlay serials are non-zero"),
    )
}

#[test]
fn ordinary_run_acquisition_horizon_bounds_payload_without_changing_semantic_end() {
    let (id, snapshot, end) = snapshot_with_text("abcdefλ");
    let mut source =
        BufferTextSourceCursor::new(id, &snapshot, CharPos0::ZERO, end, RenderFaceRef::Inherit);
    source.set_ordinary_run_horizon(CharPos0::new(2));
    let mut context = DisplaySourceContext::empty();
    let item = source.next_item(&mut context).unwrap();
    assert_eq!(item_texts(&[item.clone()]), ["ab"]);
    assert_eq!(
        item.span.end,
        DisplaySourcePosition::buffer(id, CharPos0::new(2), EmacsBytePos::new(2))
    );
    assert_eq!(source.char_at(CharPos0::new(6)).unwrap().code(), 'λ' as u32);
    assert_eq!(source.char_at(end), None);
}

#[test]
fn ordinary_run_acquisition_horizon_preserves_complete_display_replacement_extent() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
        buffer.insert("abcdef tail");
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(6)),
            Value::symbol("display"),
            Value::string("replacement"),
        );
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(2), EmacsBytePos::new(3)),
            Value::symbol("face"),
            Value::symbol("bold"),
        );
    }
    let buffer = eval.buffer_manager().get(id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::Inherit,
    );
    source.set_ordinary_run_horizon(CharPos0::new(1));
    let mut context = DisplaySourceContext::empty();
    let item = source.next_cursor_item(
        &mut context,
        crate::buffer_source::text_source::BufferTextDisplayReplacementMode::TypedReplacementItem,
    ).unwrap();
    let BufferTextCursorItem::DisplayPropertyReplacement(replacement) = item else {
        panic!("expected typed replacement");
    };
    assert_eq!(replacement.descriptor().anchor_charpos(), CharPos0::ZERO);
    assert_eq!(replacement.descriptor().resume_charpos(), 6);
    assert_eq!(source.current_char_pos(), CharPos0::new(6));
}

#[test]
fn ordinary_run_acquisition_horizon_preserves_complete_composition_element() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
        buffer.insert("ab tail");
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(2)),
            Value::symbol("composition"),
            Value::list(vec![
                Value::fixnum(0),
                Value::fixnum(2),
                Value::vector(vec![Value::fixnum('◉' as i64)]),
            ]),
        );
    }
    let buffer = eval.buffer_manager().get(id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::Inherit,
    );
    source.set_ordinary_run_horizon(CharPos0::new(1));
    let mut context = DisplaySourceContext::empty();
    let item = source.next_item(&mut context).unwrap();
    assert_eq!(item_texts(&[item.clone()]), ["◉"]);
    assert_eq!(
        item.span.end,
        DisplaySourcePosition::buffer(id, CharPos0::new(2), EmacsBytePos::new(2))
    );
    assert_eq!(source.current_char_pos(), CharPos0::new(2));
}

fn collect_items(source: &mut impl DisplayItemSource) -> Vec<DisplayItem> {
    let mut context = DisplaySourceContext::empty();
    let mut items = Vec::new();
    while let Some(item) = source.next_item(&mut context) {
        items.push(item);
    }
    items
}

fn item_texts(items: &[DisplayItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| match &item.kind {
            DisplayItemKind::TextRun(run) => Some(run.text.to_string()),
            DisplayItemKind::SourceMappedText(text) => Some(text.text.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn display_source_step_item_splits_text_run_at_buffer_charpos() {
    let buffer_id = BufferId(7);
    let item = DisplayItem::new(
        SourceSpan::new(
            DisplaySourcePosition::buffer(buffer_id, CharPos0::new(5), EmacsBytePos::new(110)),
            DisplaySourcePosition::buffer(buffer_id, CharPos0::new(8), EmacsBytePos::new(115)),
        ),
        RenderFaceRef::FaceId(FaceId::new(3)),
        DisplayItemKind::TextRun(DisplayTextRun::new("éβx")),
    );
    let source_item = DisplaySourceItem::new_for_test(item, 10, 5, Some('é'));
    let step_item = DisplaySourceStepItem::new(source_item, 100).expect("step item");

    let (prefix, suffix) = step_item
        .split_text_run_at_charpos(7, 100)
        .expect("split text run");
    let (_prefix_step, prefix_item) = prefix.into_test_render_parts().expect("prefix parts");
    let (_suffix_step, suffix_item) = suffix.into_test_render_parts().expect("suffix parts");

    let DisplayItemKind::TextRun(prefix_run) = &prefix_item.kind else {
        panic!("expected prefix text run");
    };
    let DisplayItemKind::TextRun(suffix_run) = &suffix_item.kind else {
        panic!("expected suffix text run");
    };
    assert_eq!(&*prefix_run.text, "éβ");
    assert_eq!(&*suffix_run.text, "x");
    assert_eq!(
        prefix_item.span.end,
        DisplaySourcePosition::buffer(buffer_id, CharPos0::new(7), EmacsBytePos::new(114))
    );
    assert_eq!(
        suffix_item.span.start,
        DisplaySourcePosition::buffer(buffer_id, CharPos0::new(7), EmacsBytePos::new(114))
    );
}

#[test]
fn character_fallback_retains_source_and_layout_when_shortening_a_run() {
    for text in ["abc", "éβx", "中\tq", "\txyz", "x", "é"] {
        for composition in [
            DisplayTextComposition::Independent,
            DisplayTextComposition::UnicodeFallback,
        ] {
            for edges in [
                BoxVerticalEdges::Both,
                BoxVerticalEdges::Left,
                BoxVerticalEdges::Right,
                BoxVerticalEdges::Neither,
            ] {
                let item = DisplayItem::new(
                    SourceSpan::new(
                        DisplaySourcePosition::buffer(
                            BufferId(7),
                            CharPos0::new(5),
                            EmacsBytePos::new(110),
                        ),
                        DisplaySourcePosition::buffer(
                            BufferId(7),
                            CharPos0::new(5 + text.chars().count()),
                            EmacsBytePos::new(110 + text.len()),
                        ),
                    ),
                    RenderFaceRef::FaceId(FaceId::new(3)),
                    DisplayItemKind::TextRun(DisplayTextRun::with_composition(
                        text,
                        composition.clone(),
                    )),
                )
                .with_layout(DisplayItemLayout {
                    raise: Some(0.3),
                    height: Some(1.5),
                    space_width: Some(2.0),
                    break_after_row: true,
                })
                .with_box_run_topology(true, edges);
                let mut step = DisplaySourceStepItem::new(
                    DisplaySourceItem::new_for_test(item, 10, 5, text.chars().next()),
                    100,
                )
                .expect("buffer run");
                let expected = step
                    .clone()
                    .first_text_run_char(100)
                    .unwrap_or_else(|| step.clone());
                step.retain_first_text_run_char(100);
                assert_eq!(step, expected, "{text:?}, {edges:?}");
            }
        }
    }
}

#[test]
fn character_fallback_keeps_compositions_and_nonbuffer_sources_intact() {
    let span = SourceSpan::new(
        DisplaySourcePosition::buffer(BufferId(7), CharPos0::new(5), EmacsBytePos::new(110)),
        DisplaySourcePosition::buffer(BufferId(7), CharPos0::new(8), EmacsBytePos::new(113)),
    );
    let kinds = [
        DisplayItemKind::TextRun(DisplayTextRun::with_composition(
            "abc",
            DisplayTextComposition::Automatic(Box::new(
                crate::display_item::DisplayAutomaticComposition {
                    terminal: neomacs_display_protocol::glyph_matrix::TerminalComposition {
                        cells: Box::new([]),
                        width_cols: 3,
                    },
                    advance_px: None,
                },
            )),
        )),
        DisplayItemKind::SourceMappedText(DisplaySourceMappedText::new("abc")),
        DisplayItemKind::ControlChar { ch: '\t' },
    ];
    for kind in kinds {
        let item = DisplayItem::new(span.clone(), RenderFaceRef::Inherit, kind);
        let mut step = DisplaySourceStepItem::new(
            DisplaySourceItem::new_for_test(item, 10, 5, Some('a')),
            100,
        )
        .expect("display element");
        let expected = step.clone();
        step.retain_first_text_run_char(100);
        assert_eq!(step, expected);
    }
    let item = DisplayItem::new(
        SourceSpan::new(
            DisplaySourcePosition::lisp_string(1, 0, 0),
            DisplaySourcePosition::lisp_string(1, 3, 3),
        ),
        RenderFaceRef::Inherit,
        DisplayItemKind::TextRun(DisplayTextRun::independent("abc")),
    );
    let mut step =
        DisplaySourceStepItem::new(DisplaySourceItem::new_for_test(item, 0, 0, Some('a')), 0)
            .expect("string source");
    let expected = step.clone();
    step.retain_first_text_run_char(0);
    assert_eq!(step, expected);
}

fn snapshot_with_text(text: &str) -> (BufferId, LayoutBufferSnapshot, CharPos0) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert(text);
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    (buffer_id, snapshot, end)
}

#[test]
fn buffer_character_lookahead_preserves_encoding_and_cursor_end() {
    fn check<B: LayoutBufferView>(id: BufferId, view: &B, expected: &[EmacsChar]) {
        for (index, &character) in expected.iter().enumerate() {
            // Limit the cursor to this character even when more source follows.
            let end = CharPos0::new(index + 1);
            let source = BufferTextSourceCursor::new(
                id,
                view,
                CharPos0::new(index),
                end,
                RenderFaceRef::FaceId(FaceId::new(0)),
            );
            assert_eq!(source.char_at(CharPos0::new(index)), Some(character));
            assert_eq!(source.char_at(end), None);
        }
        let end = CharPos0::new(expected.len());
        let mut source = BufferTextSourceCursor::new(
            id,
            view,
            CharPos0::ZERO,
            end,
            RenderFaceRef::FaceId(FaceId::new(0)),
        );
        // One view and cursor, with forward lookahead followed by rewinds.
        // Reference offsets come directly from the buffer encoding index.
        for index in (0..expected.len()).chain((0..expected.len()).rev()) {
            let position = CharPos0::new(index);
            assert_eq!(source.char_at(position), Some(expected[index]));
            let next = CharPos0::new(index + 1);
            assert_eq!(source.char_at(next), expected.get(index + 1).copied());
            for position in [position, next] {
                source.reset_to(position);
                assert_eq!(
                    source.source_position(),
                    DisplaySourcePosition::buffer(
                        id,
                        position,
                        view.layout_char_pos_to_emacs_byte_pos(position)
                    )
                );
            }
        }
    }

    for multibyte in [false, true] {
        let codes = if multibyte {
            vec![
                0x41,
                0xe9,
                0x754c,
                0x1f642,
                MAX_5_BYTE_CHAR,
                EmacsChar::from_byte8(0x80).code(),
                EmacsChar::from_byte8(0xff).code(),
            ]
        } else {
            vec![0x41, 0x80, 0xff]
        };
        let expected: Vec<_> = codes
            .iter()
            .map(|&code| {
                if multibyte {
                    EmacsChar::from_code(code).unwrap()
                } else {
                    EmacsChar::from_unibyte_byte(code as u8)
                }
            })
            .collect();
        let text = if multibyte {
            LispString::from_emacs_bytes(
                expected.iter().flat_map(|ch| ch.to_emacs_bytes()).collect(),
            )
        } else {
            LispString::from_unibyte(codes.iter().map(|&code| code as u8).collect())
        };
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
        buffer.set_multibyte_value(multibyte);
        buffer.insert_lisp_string(&text);
        let buffer = eval.buffer_manager().get(id).unwrap();
        check(id, buffer, &expected);
        check(id, &LayoutBufferSnapshot::from_buffer(buffer), &expected);
    }
}

#[test]
fn text_sources_preserve_emacs_non_unicode_and_raw_byte_characters_for_display() {
    let mut bytes = Vec::new();
    for character in [
        EmacsChar::from_code(MAX_5_BYTE_CHAR).expect("maximum five-byte character"),
        EmacsChar::from_byte8(0x80),
        EmacsChar::from_byte8(0xff),
    ] {
        bytes.extend(character.to_emacs_bytes());
    }

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.buffer_manager_mut()
        .get_mut(buffer_id)
        .expect("buffer")
        .insert_lisp_string(&LispString::from_emacs_bytes(bytes.clone()));
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(0)),
    );

    let buffer_items = collect_items(&mut source);
    assert_eq!(
        item_texts(&buffer_items),
        ["\\17777577", "\\200", "\\377"],
        "GNU xdisp displays non-Unicode Emacs characters by full octal code and raw-byte characters by their underlying byte"
    );
    assert!(buffer_items.iter().all(|item| {
        item.kind.semantic_face_overlay() == Some(DisplayItemFaceOverlay::EscapeGlyph)
    }));

    let value = Value::heap_string(LispString::from_emacs_bytes(bytes));
    let mut source = LispStringSourceCursor::new(
        1,
        value,
        RenderFaceRef::FaceId(FaceId::new(0)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(eval.owned_root_retainer()),
    )
    .expect("Lisp string source");
    let multibyte_string_items = collect_items(&mut source);
    assert_eq!(
        item_texts(&multibyte_string_items),
        ["\\17777577", "\\200", "\\377"],
        "buffer and Lisp-string display sources must share Emacs character semantics"
    );
    assert!(multibyte_string_items.iter().all(|item| {
        item.kind.semantic_face_overlay() == Some(DisplayItemFaceOverlay::EscapeGlyph)
    }));

    let value = Value::heap_string(LispString::from_unibyte(vec![0x80, 0xff]));
    let mut source = LispStringSourceCursor::new(
        2,
        value,
        RenderFaceRef::FaceId(FaceId::new(0)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(eval.owned_root_retainer()),
    )
    .expect("unibyte Lisp string source");
    let unibyte_string_items = collect_items(&mut source);
    assert_eq!(
        item_texts(&unibyte_string_items),
        ["\\200", "\\377"],
        "unibyte source storage must decode each high byte independently"
    );
    assert!(unibyte_string_items.iter().all(|item| {
        item.kind.semantic_face_overlay() == Some(DisplayItemFaceOverlay::EscapeGlyph)
    }));
}

fn expected_source_coords(text: &str) -> Vec<(char, usize, i64)> {
    let mut byte_offset = 0usize;
    let mut charpos = 0i64;
    text.chars()
        .map(|ch| {
            let source = (ch, byte_offset, charpos);
            byte_offset += ch.len_utf8();
            charpos += 1;
            source
        })
        .collect()
}

#[test]
fn text_source_char_classification_matches_display_items() {
    assert_eq!(
        classify_text_source_char(EmacsChar::from_char('\n')),
        TextSourceCharClassification::RowBreak
    );
    assert_eq!(
        classify_text_source_char(EmacsChar::from_char('\u{7f}')),
        TextSourceCharClassification::ControlChar { ch: '\u{7f}' }
    );
    assert_eq!(
        classify_text_source_char(EmacsChar::from_char('\u{feff}')),
        TextSourceCharClassification::Glyphless {
            ch: '\u{feff}',
            method: GlyphlessMethod::ZeroWidth,
        }
    );
    assert_eq!(
        classify_text_source_char(EmacsChar::from_char('\t')),
        TextSourceCharClassification::Text('\t')
    );
    assert_eq!(
        classify_text_source_char(EmacsChar::from_char('x')),
        TextSourceCharClassification::Text('x')
    );
}

#[test]
fn buffer_display_replacement_source_builds_items_without_appending() {
    let source =
        BufferDisplayReplacementSource::new(BufferId(7), CharPos0::new(3), EmacsBytePos::new(12));

    let stretch_item = source.display_item(
        FaceId::new(42),
        DisplayItemKind::stretch(DisplayStretch {
            width: DisplayStretchWidth::Length(DisplayLength::Pixels(16.0)),
            height: Some(DisplayLength::Pixels(9.0)),
            ascent: Some(DisplayLength::Pixels(7.0)),
        }),
    );
    assert_eq!(stretch_item.face, RenderFaceRef::FaceId(FaceId::new(42)));
    assert!(matches!(
        &stretch_item.kind,
        DisplayItemKind::Stretch(stretch)
            if matches!(
                stretch.as_ref(),
                DisplayStretch {
                    width: DisplayStretchWidth::Length(DisplayLength::Pixels(16.0)),
                    height: Some(DisplayLength::Pixels(9.0)),
                    ascent: Some(DisplayLength::Pixels(7.0)),
                }
            )
    ));

    let text_item = source.display_item(
        FaceId::new(43),
        DisplayItemKind::SourceMappedText(DisplaySourceMappedText::new("fallback")),
    );
    assert_eq!(text_item.face, RenderFaceRef::FaceId(FaceId::new(43)));
    assert!(matches!(
        text_item.kind,
        DisplayItemKind::SourceMappedText(text) if text.text.as_ref() == "fallback"
    ));
}

#[test]
fn buffer_display_replacement_source_can_span_covered_buffer_text() {
    let source = BufferDisplayReplacementSource::spanning(
        BufferId(7),
        CharPos0::new(3),
        EmacsBytePos::new(12),
        CharPos0::new(5),
        EmacsBytePos::new(18),
    );

    let text_item = source.display_item(
        FaceId::new(43),
        DisplayItemKind::SourceMappedText(DisplaySourceMappedText::new("fallback")),
    );

    assert_eq!(
        text_item.span.start,
        DisplaySourcePosition::buffer(BufferId(7), CharPos0::new(3), EmacsBytePos::new(12))
    );
    assert_eq!(
        text_item.span.end,
        DisplaySourcePosition::buffer(BufferId(7), CharPos0::new(5), EmacsBytePos::new(18))
    );
}

#[test]
fn buffer_text_item_source_single_char_maps_one_buffer_character() {
    let source = BufferTextItemSource::single_char(
        BufferId(7),
        CharPos0::new(3),
        EmacsBytePos::new(12),
        EmacsBytePos::new(16),
    );

    let item = source.item(
        RenderFaceRef::FaceId(FaceId::new(42)),
        DisplayItemKind::TextRun(DisplayTextRun::new("x")),
    );

    assert_eq!(
        item.span.start,
        DisplaySourcePosition::buffer(BufferId(7), CharPos0::new(3), EmacsBytePos::new(12))
    );
    assert_eq!(
        item.span.end,
        DisplaySourcePosition::buffer(BufferId(7), CharPos0::new(4), EmacsBytePos::new(16))
    );
}

#[test]
fn buffer_display_replacement_string_source_maps_text_to_buffer_slot() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let replacement_source =
        BufferDisplayReplacementSource::new(BufferId(7), CharPos0::new(3), EmacsBytePos::new(12));
    let string_source = LispStringSourceCursor::new(
        1,
        Value::string("fallback"),
        RenderFaceRef::FaceId(FaceId::new(42)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");
    let mut source =
        BufferDisplayReplacementStringSource::new(replacement_source, string_source, None);
    let mut context = DisplaySourceContext::empty();

    let item = source.next_item(&mut context).expect("replacement item");

    assert_eq!(item.face, RenderFaceRef::FaceId(FaceId::new(42)));
    assert_eq!(
        item.span.start,
        DisplaySourcePosition::buffer(BufferId(7), CharPos0::new(3), EmacsBytePos::new(12))
    );
    assert_eq!(
        item.span.end,
        DisplaySourcePosition::buffer(BufferId(7), CharPos0::new(4), EmacsBytePos::new(12))
    );
    assert!(matches!(
        item.kind,
        DisplayItemKind::SourceMappedText(text) if text.text.as_ref() == "fallback"
    ));
    assert!(source.next_item(&mut context).is_none());
}

#[test]
fn buffer_display_replacement_string_inherits_buffer_mouse_face() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let replacement_source =
        BufferDisplayReplacementSource::new(BufferId(7), CharPos0::new(3), EmacsBytePos::new(12));
    let pointer = crate::display_item::DisplayPointerAppearance::new(
        crate::display_item::DisplayPointerSourceRange::ending_at(
            DisplaySourcePosition::buffer(BufferId(7), CharPos0::ZERO, EmacsBytePos::new(0)),
            4,
        ),
        RenderFaceRef::FaceId(FaceId::new(11)),
    );
    let mut source = BufferDisplayReplacementStringRequest::new(
        1,
        Value::string("replacement"),
        replacement_source,
    )
    .with_pointer_appearance(Some(pointer))
    .into_source(
        FaceId::new(42),
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .unwrap();

    let item = source
        .next_item(&mut DisplaySourceContext::empty())
        .unwrap();

    assert_eq!(
        item.pointer_appearance().map(|pointer| pointer.face()),
        Some(RenderFaceRef::FaceId(FaceId::new(11)))
    );
    assert!(matches!(
        item.span.start,
        DisplaySourcePosition::Buffer { .. }
    ));
}

#[test]
fn buffer_display_replacement_string_source_ignores_display_properties_inside_replacement_string() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let replacement_source =
        BufferDisplayReplacementSource::new(BufferId(7), CharPos0::new(3), EmacsBytePos::new(12));
    let value = Value::string_with_text_properties(
        "Y",
        vec![StringTextPropertyRun {
            start: 0,
            end: 1,
            plist: Value::list(vec![Value::symbol("display"), Value::string("Z")]),
        }],
    );
    let mut source = BufferDisplayReplacementStringRequest::new(1, value, replacement_source)
        .into_source(
            FaceId::new(42),
            StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
        )
        .expect("replacement string source");

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["Y"]);
}

#[test]
fn lisp_string_source_cursor_emits_text_runs_with_source_spans() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = Value::string("abc");
    let mut source = LispStringSourceCursor::new(
        1,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["abc"]);
    assert_eq!(items[0].face, RenderFaceRef::FaceId(FaceId::new(3)));
    assert_eq!(
        items[0].span.start,
        DisplaySourcePosition::lisp_string(1, 0, 0)
    );
    assert_eq!(
        items[0].span.end,
        DisplaySourcePosition::lisp_string(1, 3, 3)
    );
}

struct BoxedFaceResolver;

impl DisplayItemFaceResolver for BoxedFaceResolver {
    fn resolve_face_ref(&mut self, base: RenderFaceRef, _face_value: Value) -> RenderFaceRef {
        base
    }

    fn resolve_face_sources(
        &mut self,
        base: RenderFaceRef,
        _sources: &OrderedFaceSources,
    ) -> RenderFaceRef {
        base
    }

    fn resolve_lisp_face_ref(
        &mut self,
        _base: RenderFaceRef,
        lisp_face_id: neovm_core::face::LispFaceId,
    ) -> RenderFaceRef {
        RenderFaceRef::FaceId(FaceId::new(
            u32::try_from(lisp_face_id.get()).expect("test face id fits protocol domain"),
        ))
    }

    fn face_has_box(&self, face: RenderFaceRef) -> bool {
        face == RenderFaceRef::FaceId(FaceId::new(3))
    }
}

#[test]
fn standalone_boxed_string_publishes_source_terminals_on_its_items() {
    use neomacs_display_protocol::face::BoxVerticalEdges;

    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut source = LispStringSourceCursor::new(
        1,
        Value::string("x\n"),
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");
    let mut resolver = BoxedFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let mut items = Vec::new();
    while let Some(item) = source.next_item(&mut context) {
        items.push(item);
    }

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].box_vertical_edges, BoxVerticalEdges::Left);
    assert!(matches!(items[1].kind, DisplayItemKind::RowBreak(_)));
    assert_eq!(items[1].box_vertical_edges, BoxVerticalEdges::Right);
}

#[test]
fn nested_boxed_string_uses_distinct_underlying_faces_at_each_boundary() {
    use neomacs_display_protocol::face::BoxVerticalEdges;

    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let boxed = RenderFaceRef::FaceId(FaceId::new(3));
    let mut frame = LispStringSourceFrame::new_with_occurrence(
        9,
        Value::string("x\n"),
        boxed,
        None,
        NestedDisplayPolicy::ModifiersOnly,
        DisplayPointerOccurrence::Source,
        DisplayStringBoxBoundaries::known(true, false),
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("nested string frame");
    let mut resolver = BoxedFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let LispStringAction::Emit(text) = frame.next_action(
        &mut context,
        TtyGlyphlessCharDisplay::default(),
        &LispStringInvisibility::default(),
    ) else {
        panic!("text item");
    };
    let LispStringAction::Emit(newline) = frame.next_action(
        &mut context,
        TtyGlyphlessCharDisplay::default(),
        &LispStringInvisibility::default(),
    ) else {
        panic!("newline item");
    };

    assert_eq!(text.box_vertical_edges, BoxVerticalEdges::Neither);
    assert!(matches!(newline.kind, DisplayItemKind::RowBreak(_)));
    assert_eq!(newline.box_vertical_edges, BoxVerticalEdges::Right);
}

struct SymbolFaceResolver;

impl DisplayItemFaceResolver for SymbolFaceResolver {
    fn face_has_box(&self, _face: RenderFaceRef) -> bool {
        false
    }

    fn resolve_face_ref(&mut self, base: RenderFaceRef, face_value: Value) -> RenderFaceRef {
        match face_value.as_bare_symbol_name() {
            Some("bold") => RenderFaceRef::FaceId(FaceId::new(7)),
            Some("font-lock-string-face") => RenderFaceRef::FaceId(FaceId::new(9)),
            _ => base,
        }
    }

    fn resolve_face_sources(
        &mut self,
        mut base: RenderFaceRef,
        sources: &OrderedFaceSources,
    ) -> RenderFaceRef {
        for value in sources.values() {
            base = self.resolve_face_ref(base, value);
        }
        base
    }

    fn resolve_lisp_face_ref(
        &mut self,
        _base: RenderFaceRef,
        lisp_face_id: neovm_core::face::LispFaceId,
    ) -> RenderFaceRef {
        RenderFaceRef::FaceId(FaceId::new(
            lisp_face_id
                .get()
                .try_into()
                .expect("test face id fits u32"),
        ))
    }

    fn resolve_pointer_face_ref(
        &mut self,
        base: RenderFaceRef,
        face_value: Value,
    ) -> Option<RenderFaceRef> {
        match face_value.as_bare_symbol_name() {
            Some("highlight") => Some(RenderFaceRef::FaceId(FaceId::new(11))),
            Some("low-mouse") => Some(RenderFaceRef::FaceId(FaceId::new(12))),
            Some("high-mouse") => Some(RenderFaceRef::FaceId(FaceId::new(13))),
            _ => self
                .resolve_face_ref(base, face_value)
                .ne(&base)
                .then(|| self.resolve_face_ref(base, face_value)),
        }
    }
}

#[test]
fn display_item_segment_source_keeps_multibyte_face_runs_aligned() {
    let base = RenderFaceRef::FaceId(FaceId::new(3));
    let mapped = DisplaySourceMappedText::from_string_run(
        "é中x",
        DisplaySourcePosition::lisp_string(4, 10, 20),
    )
    .with_lisp_face_runs(vec![
        DisplaySourceMappedFaceRun::new(1, neovm_core::face::LispFaceId::new(7)),
        DisplaySourceMappedFaceRun::new(1, None),
        DisplaySourceMappedFaceRun::new(1, neovm_core::face::LispFaceId::new(9)),
    ]);
    let item = DisplayItem::new(
        SourceSpan::synthetic(5, 0, 1),
        base,
        DisplayItemKind::SourceMappedText(mapped),
    );
    let mut source = DisplayItemSegmentSource::new(item);
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let mut segments = Vec::new();
    while let Some(item) = source.next_item(&mut context) {
        segments.push(item);
    }

    assert_eq!(item_texts(&segments), ["é", "中", "x"]);
    assert_eq!(
        segments.iter().map(|item| item.face).collect::<Vec<_>>(),
        [
            RenderFaceRef::FaceId(FaceId::new(7)),
            base,
            RenderFaceRef::FaceId(FaceId::new(9)),
        ]
    );
    assert_eq!(
        segments
            .iter()
            .map(|item| match &item.kind {
                DisplayItemKind::SourceMappedText(mapped) => {
                    mapped.glyph_string_start().cloned().expect("string origin")
                }
                other => panic!("unexpected segment kind: {other:?}"),
            })
            .collect::<Vec<_>>(),
        [
            DisplaySourcePosition::lisp_string(4, 10, 20),
            DisplaySourcePosition::lisp_string(4, 11, 22),
            DisplaySourcePosition::lisp_string(4, 12, 25),
        ]
    );
    assert!(
        segments
            .iter()
            .all(|item| item.span == SourceSpan::synthetic(5, 0, 1))
    );
}

#[test]
fn display_table_face_run_terminals_compare_with_the_replaced_source_face() {
    use neomacs_display_protocol::face::BoxVerticalEdges;

    let mapped = |base, mapped_face| {
        DisplayItem::new(
            SourceSpan::synthetic(5, 0, 1),
            base,
            DisplayItemKind::SourceMappedText(
                DisplaySourceMappedText::from_string_run(
                    "x",
                    DisplaySourcePosition::lisp_string(4, 10, 20),
                )
                .with_lisp_face_runs(vec![DisplaySourceMappedFaceRun::new(
                    1,
                    neovm_core::face::LispFaceId::new(mapped_face),
                )]),
            ),
        )
    };
    let boxed = RenderFaceRef::FaceId(FaceId::new(3));
    let unboxed = RenderFaceRef::FaceId(FaceId::new(4));
    let mut resolver = BoxedFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let output_box = DisplayItemSegmentSource::new(mapped(unboxed, 3))
        .next_item(&mut context)
        .expect("mapped boxed run");
    assert_eq!(output_box.box_vertical_edges, BoxVerticalEdges::Both);

    let output_plain = DisplayItemSegmentSource::new(mapped(boxed, 4))
        .next_item(&mut context)
        .expect("mapped unboxed run");
    assert_eq!(output_plain.box_vertical_edges, BoxVerticalEdges::Neither);
}

#[test]
fn display_item_segment_source_splits_embedded_newlines_with_faces_and_dpvec_indices() {
    let base = RenderFaceRef::FaceId(FaceId::new(3));
    let mapped = DisplaySourceMappedText::new("$\n\nX").with_lisp_face_runs(vec![
        DisplaySourceMappedFaceRun::new(1, neovm_core::face::LispFaceId::new(7)),
        DisplaySourceMappedFaceRun::new(1, None),
        DisplaySourceMappedFaceRun::new(1, neovm_core::face::LispFaceId::new(9)),
        DisplaySourceMappedFaceRun::new(1, neovm_core::face::LispFaceId::new(11)),
    ]);
    let item = DisplayItem::new(
        SourceSpan::synthetic(5, 0, 1),
        base,
        DisplayItemKind::SourceMappedText(mapped),
    );
    let mut source = DisplayItemSegmentSource::new(item);
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    assert_eq!(source.next_dpvec_index(), 0);
    let seg0 = source.next_item(&mut context).expect("prefix text");
    assert_eq!(seg0.face, RenderFaceRef::FaceId(FaceId::new(7)));
    assert!(matches!(
        &seg0.kind,
        DisplayItemKind::SourceMappedText(m) if &*m.text == "$" && m.dpvec_start_index() == 0
    ));
    assert_eq!(source.next_dpvec_index(), 1);

    let seg1 = source.next_item(&mut context).expect("first newline");
    assert_eq!(seg1.face, base);
    assert!(matches!(seg1.kind, DisplayItemKind::RowBreak(_)));
    assert_eq!(source.next_dpvec_index(), 2);

    let seg2 = source.next_item(&mut context).expect("second newline");
    assert_eq!(seg2.face, RenderFaceRef::FaceId(FaceId::new(9)));
    assert!(matches!(seg2.kind, DisplayItemKind::RowBreak(_)));
    assert_eq!(source.next_dpvec_index(), 3);

    let seg3 = source.next_item(&mut context).expect("suffix text");
    assert_eq!(seg3.face, RenderFaceRef::FaceId(FaceId::new(11)));
    assert!(matches!(
        &seg3.kind,
        DisplayItemKind::SourceMappedText(m) if &*m.text == "X" && m.dpvec_start_index() == 3
    ));
    assert_eq!(source.next_dpvec_index(), 4);
    assert!(!source.has_remaining());
    assert!(source.next_item(&mut context).is_none());
}

#[test]
fn display_item_segment_source_skip_to_next_row_break_stops_mid_vector_or_exhausts() {
    let make_source = |text: &str, start_idx: usize| {
        let mapped = DisplaySourceMappedText::new(text)
            .with_lisp_face_runs(vec![DisplaySourceMappedFaceRun::new(
                text.chars().count(),
                None,
            )])
            .into_display_vector_suffix(start_idx);
        DisplayItemSegmentSource::new(DisplayItem::new(
            SourceSpan::synthetic(5, 0, 1),
            RenderFaceRef::FaceId(FaceId::new(3)),
            DisplayItemKind::SourceMappedText(mapped),
        ))
    };

    let mut first = make_source("ab\ncd\ne", 0);
    assert_eq!(
        first.skip_to_next_row_break(),
        DisplayVectorTruncateSkip::ResumeAfterEmbeddedNewline {
            next_dpvec_index: 3
        }
    );

    let mut second = make_source("ab\ncd\ne", 3);
    assert_eq!(
        second.skip_to_next_row_break(),
        DisplayVectorTruncateSkip::ResumeAfterEmbeddedNewline {
            next_dpvec_index: 6
        }
    );

    let mut tail = make_source("ab\ncd\ne", 6);
    assert_eq!(
        tail.skip_to_next_row_break(),
        DisplayVectorTruncateSkip::NoNewlineInVector
    );

    let mut trailing = make_source("ab\n", 0);
    assert_eq!(
        trailing.skip_to_next_row_break(),
        DisplayVectorTruncateSkip::ConsumedTrailingNewline
    );
}

#[test]
fn display_source_text_position_tracks_and_resets_dpvec_index() {
    let text = EmacsTextSlice::multibyte(b"A\nB");
    let mut pos = DisplaySourceTextPosition::new(1, 1);
    pos.set_dpvec_index(2);
    assert_eq!(pos.dpvec_index(), 2);

    let peek = pos.peek_step_char(text).expect("peek newline");
    assert_eq!(peek.ch(), '\n');
    assert_eq!(pos.dpvec_index(), 2);
    assert_eq!(pos.charpos(), 1);

    let same_char = pos.with_charpos(1);
    assert_eq!(same_char.dpvec_index(), 2);
    let moved_char = pos.with_charpos(2);
    assert_eq!(moved_char.dpvec_index(), 0);

    let consumed = pos.consume_step_char(text).expect("consume newline");
    assert_eq!(consumed.ch(), '\n');
    assert_eq!(pos.charpos(), 2);
    assert_eq!(pos.dpvec_index(), 0);
}

#[test]
fn display_source_text_position_unibyte_steps_raw_bytes_not_utf8() {
    // Valid 3-byte UTF-8 sequence for U+4E2D ('中') plus ASCII '\n' and 'Z'.
    let text = EmacsTextSlice::unibyte(b"A\xe4\xb8\xad\nZ");
    let mut pos = DisplaySourceTextPosition::new(1, 1);

    let peek = pos.peek_step_char(text).expect("peek raw byte");
    assert_eq!(peek.character(), EmacsChar::from_unibyte_byte(0xE4));
    assert!(peek.character().is_byte8());

    let step = pos.consume_step_char(text).expect("consume raw byte 0xE4");
    assert_eq!(step.character(), EmacsChar::from_unibyte_byte(0xE4));
    assert_eq!(pos.byte_idx(), 2);
    assert_eq!(pos.charpos(), 2);

    pos.skip_chars_until(text, 4);
    assert_eq!(pos.byte_idx(), 4);
    assert_eq!(pos.charpos(), 4);

    let mut line_pos = DisplaySourceTextPosition::new(0, 0);
    assert!(line_pos.consume_until_line_break(text));
    assert_eq!(line_pos.byte_idx(), 5);
    assert_eq!(line_pos.charpos(), 5);

    let mut one_and_line = DisplaySourceTextPosition::new(1, 1);
    assert!(one_and_line.consume_one_then_until_line_break(text));
    assert_eq!(one_and_line.byte_idx(), 5);
    assert_eq!(one_and_line.charpos(), 5);
}

struct ResolvedDisplayPropertyResolver {
    seen_face: Option<RenderFaceRef>,
}

impl DisplayItemFaceResolver for ResolvedDisplayPropertyResolver {
    fn face_has_box(&self, _face: RenderFaceRef) -> bool {
        false
    }

    fn resolve_face_ref(&mut self, base: RenderFaceRef, face_value: Value) -> RenderFaceRef {
        match face_value.as_bare_symbol_name() {
            Some("bold") => RenderFaceRef::FaceId(FaceId::new(7)),
            _ => base,
        }
    }

    fn resolve_face_sources(
        &mut self,
        mut base: RenderFaceRef,
        sources: &OrderedFaceSources,
    ) -> RenderFaceRef {
        for value in sources.values() {
            base = self.resolve_face_ref(base, value);
        }
        base
    }

    fn resolve_display_media_replacement(
        &mut self,
        display_prop: Value,
        _image_slice: Option<crate::display_spec::DisplayImageSliceSpec>,
        face: RenderFaceRef,
    ) -> Option<DisplayMediaReplacement> {
        self.seen_face = Some(face);
        if display_prop.cons_car().is_bare_symbol_named("image") {
            Some(DisplayMediaReplacement::image(DisplayImageItem {
                image_id: 42,
                source_rect: neomacs_display_protocol::ImageSourceRect::FULL,
                width: 64.0,
                height: 32.0,
                ascent: 32.0,
                horizontal_margin: 0.0,
                vertical_margin: 0.0,
                opaque_background: None,
                presentation: neomacs_display_protocol::ImageGlyphPresentation::Texture,
                shown: None,
            }))
        } else {
            None
        }
    }
}

#[test]
fn display_property_source_action_classifies_strings_typed_items_and_resolver_fallback() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let base_face = RenderFaceRef::FaceId(FaceId::new(7));
    let mut resolver = ResolvedDisplayPropertyResolver { seen_face: None };

    {
        let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

        let display_string = DisplayPropertySourcePlan::new(
            Value::string("displayed"),
            &crate::display_when::DisplayWhenConditions::structural(),
            crate::display_property::DisplayPropertyObject::Buffer,
            crate::display_property::DisplayPropertyTarget::Graphical,
        );
        match display_string.source_action(
            &mut context,
            DisplayPropertySourceFaces::Buffer {
                effective: base_face,
            },
            EmacsChar::from_char('x'),
        ) {
            DisplayPropertySourceAction::PushReplacement { value, base_face } => {
                assert_eq!(
                    value.as_runtime_string_owned().as_deref(),
                    Some("displayed")
                );
                assert_eq!(base_face, RenderFaceRef::FaceId(FaceId::new(7)));
            }
            action => panic!("expected replacement string action, got {action:?}"),
        }

        let space_spec = Value::list(vec![
            Value::symbol("space"),
            Value::keyword(":width"),
            Value::fixnum(2),
        ]);
        let space_plan = DisplayPropertySourcePlan::new(
            space_spec,
            &crate::display_when::DisplayWhenConditions::structural(),
            crate::display_property::DisplayPropertyObject::Buffer,
            crate::display_property::DisplayPropertyTarget::Graphical,
        );
        match space_plan.source_action(
            &mut context,
            DisplayPropertySourceFaces::Buffer {
                effective: base_face,
            },
            EmacsChar::from_char(' '),
        ) {
            DisplayPropertySourceAction::Emit {
                kind: DisplayItemKind::Stretch(stretch),
                layout,
            } if matches!(
                stretch.as_ref(),
                DisplayStretch {
                    width: DisplayStretchWidth::Length(DisplayLength::Em(2.0)),
                    height: None,
                    ascent: None,
                }
            ) =>
            {
                assert_eq!(layout, DisplayItemLayout::default())
            }
            action => panic!("expected typed space action, got {action:?}"),
        }

        let image_plan = DisplayPropertySourcePlan::new(
            Value::list(vec![Value::symbol("image")]),
            &crate::display_when::DisplayWhenConditions::structural(),
            crate::display_property::DisplayPropertyObject::Buffer,
            crate::display_property::DisplayPropertyTarget::Graphical,
        );
        match image_plan.source_action(
            &mut context,
            DisplayPropertySourceFaces::Buffer {
                effective: base_face,
            },
            EmacsChar::from_char('x'),
        ) {
            DisplayPropertySourceAction::Emit {
                kind: DisplayItemKind::MediaReplacement(media),
                layout,
            } if matches!(
                media.as_ref(),
                DisplayMediaReplacement {
                    width: 64.0,
                    height: 32.0,
                    ..
                }
            ) =>
            {
                assert_eq!(layout, DisplayItemLayout::default())
            }
            action => panic!("expected resolved image action, got {action:?}"),
        }
    }

    assert_eq!(resolver.seen_face, Some(base_face));
}

#[test]
fn display_property_string_base_face_is_explicit_for_buffer_and_string_sources() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let effective = RenderFaceRef::FaceId(FaceId::new(7));
    let underlying = RenderFaceRef::FaceId(FaceId::new(3));
    let plan = DisplayPropertySourcePlan::new(
        Value::string("displayed"),
        &crate::display_when::DisplayWhenConditions::structural(),
        crate::display_property::DisplayPropertyObject::Buffer,
        crate::display_property::DisplayPropertyTarget::Graphical,
    );
    let mut context = DisplaySourceContext::empty();

    let buffer_action = plan.source_action(
        &mut context,
        DisplayPropertySourceFaces::Buffer { effective },
        EmacsChar::from_char('x'),
    );
    assert!(matches!(
        buffer_action,
        DisplayPropertySourceAction::PushReplacement {
            base_face,
            ..
        } if base_face == effective
    ));

    let string_action = plan.source_action(
        &mut context,
        DisplayPropertySourceFaces::LispString {
            effective,
            underlying,
        },
        EmacsChar::from_char('x'),
    );
    assert!(matches!(
        string_action,
        DisplayPropertySourceAction::PushReplacement {
            base_face,
            ..
        } if base_face == underlying
    ));
}

#[test]
fn display_property_source_replacement_resolves_direct_media_item() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let media = DisplayMediaReplacement::xwidget(crate::display_item::DisplayXwidgetItem {
        xwidget_id: neomacs_display_protocol::XwidgetId::new(21),
        webview_id: neomacs_display_protocol::WebViewId::new(210),
        width: 30.0,
        height: 12.0,
    });
    let mut context = DisplaySourceContext::empty();
    let classification = crate::display_property::DisplayPropertyClassification::new_for_test(
        Some(crate::display_property::DisplayReplacementProperty::Media(
            crate::display_property::DisplayMediaReplacementProperty::Xwidget(media.clone()),
        )),
        Value::NIL,
        Default::default(),
    );

    let replacement = DisplayPropertySourceReplacement::resolve(
        &mut context,
        Value::NIL,
        &classification,
        RenderFaceRef::FaceId(FaceId::new(7)),
        EmacsChar::from_char('x'),
    );

    let DisplayPropertySourceReplacement::Item(DisplayItemKind::MediaReplacement(resolved)) =
        replacement
    else {
        panic!("expected direct media replacement item");
    };
    assert_eq!(*resolved, media);
}

#[test]
fn display_property_source_action_builds_cursor_actions() {
    let span = SourceSpan::synthetic(3, 0, 1);
    let face = RenderFaceRef::FaceId(FaceId::new(7));
    let layout = DisplayItemLayout {
        raise: Some(0.25),
        height: None,
        space_width: None,
        break_after_row: false,
    };

    let emit = DisplayPropertySourceAction::Emit {
        kind: DisplayItemKind::SourceMappedText(DisplaySourceMappedText::new("x")),
        layout,
    }
    .into_cursor_action(span.clone(), face);

    let DisplayPropertySourceCursorAction::Emit(item) = emit else {
        panic!("expected emitted cursor item");
    };
    assert_eq!(item.span, span);
    assert_eq!(item.face, face);
    assert_eq!(item.layout, layout);

    let fallthrough = DisplayPropertySourceAction::Ignore {
        layout,
        min_width: None,
    }
    .into_cursor_action(span, face);
    assert_eq!(
        fallthrough,
        DisplayPropertySourceCursorAction::FallThrough {
            layout,
            min_width: None,
        }
    );
}

#[test]
fn lisp_string_source_cursor_resolves_face_property() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = Value::string_with_text_properties(
        "abc",
        vec![StringTextPropertyRun {
            start: 1,
            end: 2,
            plist: Value::list(vec![Value::symbol("face"), Value::symbol("bold")]),
        }],
    );
    let mut source = LispStringSourceCursor::new(
        2,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let mut items = Vec::new();
    while let Some(item) = source.next_item(&mut context) {
        items.push(item);
    }

    assert_eq!(item_texts(&items), ["a", "b", "c"]);
    assert_eq!(items[0].face, RenderFaceRef::FaceId(FaceId::new(3)));
    assert_eq!(items[1].face, RenderFaceRef::FaceId(FaceId::new(7)));
    assert_eq!(items[2].face, RenderFaceRef::FaceId(FaceId::new(3)));
}

#[test]
fn lisp_string_source_cursor_reads_live_invisibility_and_preserves_source_spans() {
    use neovm_core::emacs_core::value::borrow_string_text_properties_table_for_value;

    let eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let scope = StringSourceRootScope::Rooted(eval.owned_root_retainer());
    let buffer = eval.buffer_manager().current_buffer().unwrap();
    let value = Value::string_with_text_properties(
        "aaX\nYzz",
        vec![StringTextPropertyRun {
            start: 2,
            end: 5,
            plist: Value::list(vec![Value::symbol("probe"), Value::T]),
        }],
    );
    let make_source = || {
        LispStringSourceCursor::new(
            14,
            value,
            RenderFaceRef::FaceId(FaceId::new(3)),
            LispStringSourceOrigin::Normal,
            scope.clone(),
        )
        .expect("string source")
        .with_invisibility(LispStringInvisibility::capture(buffer, &eval))
    };
    let warm = collect_items(&mut make_source());
    assert!(
        warm.iter()
            .any(|item| matches!(item.kind, DisplayItemKind::RowBreak(_)))
    );

    // Keep an existing projected frame as well as checking a fresh cursor.
    let mut captured = make_source();
    let table = borrow_string_text_properties_table_for_value(value).unwrap();
    table
        .expose_properties_plist_at_char_pos(CharPos0::new(2))
        .set_car(Value::symbol("invisible"));

    for items in [
        collect_items(&mut captured),
        collect_items(&mut make_source()),
    ] {
        assert_eq!(items.len(), 2);
        assert_eq!(item_texts(&items), ["aa", "zz"]);
        assert_eq!(
            items[1].span,
            SourceSpan::new(
                DisplaySourcePosition::lisp_string(14, 5, 5),
                DisplaySourcePosition::lisp_string(14, 7, 7),
            ),
        );
    }
}

#[test]
fn string_visibility_capture_rejects_retired_scope() {
    let retired = {
        let evaluator = neovm_core::emacs_core::eval_hook_installers::new_context();
        StringSourceRootScope::Rooted(evaluator.owned_root_retainer())
    };
    let mut evaluator = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffers = evaluator.buffer_manager_mut();
    let buffer = buffers.current_buffer_mut().unwrap();
    buffer.set_buffer_local(
        "buffer-invisibility-spec",
        Value::list(vec![Value::symbol("folded")]),
    );
    assert!(matches!(
        LispStringInvisibility::try_capture(buffer, &retired),
        Err(RetiredStringSourceRoots),
    ));
}

#[test]
fn lisp_string_source_cursor_groups_invisible_runs_and_draws_one_ellipsis() {
    let eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let scope = StringSourceRootScope::Rooted(eval.owned_root_retainer());
    let ordinary = Value::symbol("string-hidden");
    let folded = Value::symbol("string-folded");
    let value = Value::string_with_text_properties(
        "AqxyZ",
        vec![
            StringTextPropertyRun {
                start: 1,
                end: 2,
                plist: Value::list(vec![
                    Value::symbol("invisible"),
                    ordinary,
                    Value::symbol("display"),
                    Value::string("R"),
                ]),
            },
            StringTextPropertyRun {
                start: 2,
                end: 3,
                plist: Value::list(vec![Value::symbol("invisible"), ordinary]),
            },
            StringTextPropertyRun {
                start: 3,
                end: 4,
                plist: Value::list(vec![
                    Value::symbol("invisible"),
                    folded,
                    Value::symbol("display"),
                    Value::string("skipped replacement"),
                ]),
            },
        ],
    );
    let mut source = LispStringSourceCursor::new(
        15,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        scope,
    )
    .expect("string source")
    .with_invisibility(LispStringInvisibility {
        spec: Value::list(vec![ordinary, Value::cons(folded, Value::T)]),
        ..Default::default()
    });
    let items = collect_items(&mut source);
    assert_eq!(item_texts(&items), ["A", "R", "...", "Z"]);
    assert_eq!(
        items[2].span,
        SourceSpan::new(
            DisplaySourcePosition::lisp_string(15, 2, 2),
            DisplaySourcePosition::lisp_string(15, 4, 4),
        ),
    );
}

#[test]
fn lisp_string_source_cursor_renders_explicit_composition_property_replacement() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = Value::string_with_text_properties(
        "* H",
        vec![StringTextPropertyRun {
            start: 0,
            end: 1,
            plist: Value::list(vec![
                Value::symbol("composition"),
                Value::list(vec![
                    Value::fixnum(0),
                    Value::fixnum(1),
                    Value::vector(vec![Value::fixnum('◉' as i64)]),
                ]),
            ]),
        }],
    );
    let mut source = LispStringSourceCursor::new(
        5,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["◉", " H"]);
}

#[test]
fn lisp_string_source_cursor_resolves_display_property_through_context() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let display_spec = Value::list(vec![Value::symbol("image")]);
    let value = Value::string_with_text_properties(
        "x",
        vec![StringTextPropertyRun {
            start: 0,
            end: 1,
            plist: Value::list(vec![
                Value::symbol("face"),
                Value::symbol("bold"),
                Value::symbol("display"),
                display_spec,
            ]),
        }],
    );
    let mut source = LispStringSourceCursor::new(
        4,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");
    let mut resolver = ResolvedDisplayPropertyResolver { seen_face: None };

    let item = {
        let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
        let item = source.next_item(&mut context).expect("display item");
        assert!(source.next_item(&mut context).is_none());
        item
    };

    assert_eq!(
        resolver.seen_face,
        Some(RenderFaceRef::FaceId(FaceId::new(7)))
    );
    assert!(matches!(
        &item.kind,
        DisplayItemKind::MediaReplacement(media)
            if matches!(
                media.as_ref(),
                DisplayMediaReplacement {
                    width: 64.0,
                    height: 32.0,
                    ..
                }
            )
    ));
    assert_eq!(item.face, RenderFaceRef::FaceId(FaceId::new(7)));
}

#[test]
fn lisp_string_automatic_compositions_respect_rules_and_object_boundaries() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        r##"(progn
      (setq auto-composition-mode t auto-composition-function 'auto-compose-chars
            composition-function-table (make-char-table nil))
      (aset composition-function-table #x301 (list (vector ".́" 1 'font-shape-gstring)))
      (aset composition-function-table ?x (list (vector "xy" 0 'font-shape-gstring))))"##,
    )
    .expect("explicit composition rules");
    let rules = crate::neovm_bridge::current_string_composition_rules(&eval);
    assert!(rules.is_some());
    let collect = |value, rules| {
        let mut source = LispStringSourceCursor::new(
            1,
            value,
            RenderFaceRef::FaceId(FaceId::new(0)),
            LispStringSourceOrigin::Normal,
            StringSourceRootScope::Rooted(eval.owned_root_retainer()),
        )
        .expect("string");
        let mut context = DisplaySourceContext::empty().with_automatic_composition(rules);
        let mut items = Vec::new();
        while let Some(item) = source.next_item(&mut context) {
            items.push(item);
        }
        items
    };
    let items = collect(Value::string("Aéz"), rules);
    assert_eq!(
        items
            .iter()
            .map(|item| item.kind.clone())
            .collect::<Vec<_>>(),
        vec![
            DisplayItemKind::TextRun(DisplayTextRun::independent("A")),
            DisplayItemKind::TextRun(DisplayTextRun::automatic("é")),
            DisplayItemKind::TextRun(DisplayTextRun::independent("z")),
        ]
    );
    assert_eq!(
        items[1].span,
        SourceSpan::new(
            DisplaySourcePosition::lisp_string(1, 1, 1),
            DisplaySourcePosition::lisp_string(1, 3, 4),
        )
    );
    for value in [
        Value::string("e"),
        Value::string("́"),
        Value::heap_string(neovm_core::heap_types::LispString::from_unibyte(
            b"xy".to_vec(),
        )),
    ] {
        let items = collect(value, rules);
        assert!(items.iter().all(|item| matches!(&item.kind, DisplayItemKind::TextRun(run) if matches!(run.composition, DisplayTextComposition::Independent))));
    }
    let disabled = collect(Value::string("é"), None);
    assert_eq!(
        disabled[0].kind,
        DisplayItemKind::TextRun(DisplayTextRun::independent("é"))
    );
    let replacement = Value::string_with_text_properties(
        "X",
        vec![StringTextPropertyRun {
            start: 0,
            end: 1,
            plist: Value::list(vec![Value::symbol("display"), Value::string("é")]),
        }],
    );
    let nested = collect(replacement, rules);
    assert_eq!(nested.len(), 1);
    assert_eq!(
        nested[0].kind,
        DisplayItemKind::TextRun(DisplayTextRun::automatic("é"))
    );
}

#[test]
fn lisp_string_source_cursor_uses_font_lock_face_when_face_is_absent() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = Value::string_with_text_properties(
        "xy",
        vec![StringTextPropertyRun {
            start: 0,
            end: 1,
            plist: Value::list(vec![
                Value::symbol("font-lock-face"),
                Value::symbol("font-lock-string-face"),
            ]),
        }],
    );
    let mut source = LispStringSourceCursor::new(
        3,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let first = source.next_item(&mut context).expect("first item");
    let second = source.next_item(&mut context).expect("second item");

    assert_eq!(
        first.kind,
        DisplayItemKind::TextRun(DisplayTextRun::independent("x"))
    );
    assert_eq!(first.face, RenderFaceRef::FaceId(FaceId::new(9)));
    assert_eq!(
        second.kind,
        DisplayItemKind::TextRun(DisplayTextRun::independent("y"))
    );
    assert_eq!(second.face, RenderFaceRef::FaceId(FaceId::new(3)));
}

#[test]
fn lisp_string_source_cursor_parses_display_space_width_as_stretch() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = Value::string_with_text_properties(
        "a b",
        vec![StringTextPropertyRun {
            start: 1,
            end: 2,
            plist: Value::list(vec![
                Value::symbol("display"),
                Value::list(vec![
                    Value::symbol("space"),
                    Value::keyword(":width"),
                    Value::fixnum(3),
                ]),
            ]),
        }],
    );
    let mut source = LispStringSourceCursor::new(
        4,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["a", "b"]);
    assert_eq!(
        items[1].kind,
        DisplayItemKind::stretch(DisplayStretch {
            width: DisplayStretchWidth::Length(DisplayLength::Em(3.0)),
            height: None,
            ascent: None,
        })
    );
}

#[test]
fn lisp_string_source_cursor_parses_display_space_align_to_as_typed_expression() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = Value::string_with_text_properties(
        " ",
        vec![StringTextPropertyRun {
            start: 0,
            end: 1,
            plist: Value::list(vec![
                Value::symbol("display"),
                Value::list(vec![
                    Value::symbol("space"),
                    Value::keyword(":align-to"),
                    Value::list(vec![
                        Value::symbol("-"),
                        Value::symbol("right"),
                        Value::fixnum(2),
                    ]),
                ]),
            ]),
        }],
    );
    let mut source = LispStringSourceCursor::new(
        5,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");

    let item = source
        .next_item(&mut DisplaySourceContext::empty())
        .expect("item");

    assert_eq!(
        item.kind,
        DisplayItemKind::stretch(DisplayStretch {
            width: DisplayStretchWidth::AlignTo(Value::list(vec![
                Value::symbol("-"),
                Value::symbol("right"),
                Value::fixnum(2),
            ])),
            height: None,
            ascent: None,
        })
    );
}

#[test]
fn lisp_string_source_cursor_emits_explicit_newline_row_breaks() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = Value::string("a\nb");
    let mut source = LispStringSourceCursor::new(
        6,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");
    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["a", "b"]);
    assert!(matches!(items[1].kind, DisplayItemKind::RowBreak(_)));
}

#[test]
fn lisp_string_source_cursor_emits_control_and_glyphless_items() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    // U+FFFC (OBJECT REPLACEMENT, So) is printable-but-glyphless so it stays a
    // glyphless item; a non-printable char like U+FFF0 instead escapes to
    // `\`+octal (see the escape-glyph-octal tests).
    let value = Value::string("a\u{0001}\u{fffc}b");
    let mut source = LispStringSourceCursor::new(
        7,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["a", "b"]);
    assert_eq!(
        items[1].kind,
        DisplayItemKind::ControlChar { ch: '\u{0001}' }
    );
    assert_eq!(
        items[2].kind,
        DisplayItemKind::Glyphless(DisplayGlyphless {
            ch: '\u{fffc}',
            method: GlyphlessMethod::EmptyBox,
        })
    );
}

/// Non-printable chars -- the C1 controls (U+0080..U+009F), the unassigned
/// specials (U+FFF0..U+FFF8), and the noncharacters (U+FFFE/U+FFFF, U+FDD0..) --
/// classify as GNU's escape-glyph `\`+octal escape, NOT a glyphless hex-code
/// box (checked BEFORE the glyphless methods, GNU `!CHAR_PRINTABLE_P`).
#[test]
fn classify_non_printable_c1_and_specials_as_escape_octal() {
    for (ch, octal) in [
        ('\u{0080}', "\\200"),
        ('\u{009f}', "\\237"),
        ('\u{fff0}', "\\177760"),
        ('\u{ffff}', "\\177777"),
        ('\u{fdd0}', "\\176720"),
    ] {
        assert_eq!(
            classify_text_source_char(EmacsChar::from_char(ch)),
            TextSourceCharClassification::EscapeOctal {
                displayed_code: ch as u32,
            },
            "{ch:?} must classify as escape-octal"
        );
        assert_eq!(
            escape_glyph_octal_text(ch as u32),
            octal,
            "octal text for {ch:?}"
        );
    }
    // A printable-but-glyphless char (U+FFFC, So) is NOT escaped -- it stays a
    // glyphless item so the two behaviors don't collide.
    assert!(matches!(
        classify_text_source_char(EmacsChar::from_char('\u{fffc}')),
        TextSourceCharClassification::Glyphless { .. }
    ));
}

#[test]
fn lisp_string_source_cursor_pushes_display_string_replacement_source() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let replacement = Value::string("YZ");
    let value = Value::string_with_text_properties(
        "axb",
        vec![StringTextPropertyRun {
            start: 1,
            end: 2,
            plist: Value::list(vec![Value::symbol("display"), replacement]),
        }],
    );
    let mut source = LispStringSourceCursor::new(
        7,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["a", "YZ", "b"]);
    let DisplaySourcePosition::LispString { source_id, .. } = items[1].span.start else {
        panic!("replacement text should come from a Lisp string source");
    };
    assert_ne!(
        source_id,
        DisplaySourceId::new(7),
        "replacement string should be emitted from a nested source frame, not flattened into the parent span"
    );
}

#[test]
fn lisp_string_source_cursor_ignores_display_properties_inside_display_string_replacement() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let replacement = Value::string_with_text_properties(
        "Y",
        vec![StringTextPropertyRun {
            start: 0,
            end: 1,
            plist: Value::list(vec![Value::symbol("display"), Value::string("Z")]),
        }],
    );
    let value = Value::string_with_text_properties(
        "x",
        vec![StringTextPropertyRun {
            start: 0,
            end: 1,
            plist: Value::list(vec![Value::symbol("display"), replacement]),
        }],
    );
    let mut source = LispStringSourceCursor::new(
        7,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["Y"]);
}

#[test]
fn display_sources_parse_xwidget_display_specs_as_typed_items() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    let xwidget = Value::make_xwidget(
        Value::symbol("webkit"),
        Value::string("Title"),
        Value::make_buffer(buffer_id),
        96,
        54,
        1234,
        neomacs_display_protocol::WebViewId::new(5678),
    );
    let display_spec = Value::list(vec![
        Value::symbol("xwidget"),
        Value::keyword("xwidget"),
        xwidget,
    ]);

    let mut lisp_source = LispStringSourceCursor::new(
        8,
        Value::string_with_text_properties(
            "x",
            vec![StringTextPropertyRun {
                start: 0,
                end: 1,
                plist: Value::list(vec![Value::symbol("display"), display_spec]),
            }],
        ),
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(eval.owned_root_retainer()),
    )
    .expect("string source");
    let lisp_items = collect_items(&mut lisp_source);

    assert!(matches!(
        &lisp_items[0].kind,
        DisplayItemKind::MediaReplacement(media)
            if matches!(
                media.as_ref(),
                DisplayMediaReplacement {
                    width: 96.0,
                    height: 54.0,
                    ..
                }
            )
    ));

    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("x");
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(0));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("display"),
            display_spec,
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut buffer_source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let buffer_items = collect_items(&mut buffer_source);

    assert_eq!(buffer_items[0].kind, lisp_items[0].kind);
}

#[test]
fn buffer_text_source_cursor_emits_text_runs_with_buffer_spans() {
    let (buffer_id, snapshot, end) = snapshot_with_text("ab中");
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["ab中"]);
    assert_eq!(items[0].face, RenderFaceRef::FaceId(FaceId::new(3)));
    assert_eq!(
        items[0].span.start,
        DisplaySourcePosition::buffer(
            buffer_id,
            CharPos0::new(0),
            neovm_core::buffer::EmacsBytePos::new(0)
        )
    );
    assert_eq!(
        items[0].span.end,
        DisplaySourcePosition::buffer(
            buffer_id,
            CharPos0::new(3),
            snapshot.layout_char_pos_to_emacs_byte_pos(CharPos0::new(3))
        )
    );
}

/// Build a snapshot whose first buffer char carries an `indent-bars-display`
/// property = `(space :width 2)`, optionally with `char-property-alias-alist`
/// mapping `display` → `indent-bars-display`. Uses the obarray-capturing
/// snapshot so the alias-alist default is visible to the walk. Every Lisp value
/// is built inside the live `Context` so they share its heap.
fn snapshot_with_aliased_indent_bars_display(
    configure_alias: bool,
) -> (
    neovm_core::emacs_core::eval::Context,
    BufferId,
    LayoutBufferSnapshot,
    CharPos0,
) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    if configure_alias {
        let alias_alist = Value::list(vec![Value::list(vec![
            Value::symbol("display"),
            Value::symbol("indent-bars-display"),
        ])]);
        eval.store_variable_by_name("char-property-alias-alist", alias_alist);
    }
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("ab");
        let display_spec = Value::list(vec![
            Value::symbol("space"),
            Value::keyword(":width"),
            Value::fixnum(2),
        ]);
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(0));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("indent-bars-display"),
            display_spec,
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer_with_obarray(buffer, eval.variables());
    (eval, buffer_id, snapshot, end)
}

#[test]
fn buffer_display_property_resolves_through_char_property_alias_alist() {
    // indent-bars' character mode records its bar glyphs under an ALIAS name
    // (`indent-bars-display`) declared in `char-property-alias-alist`. GNU's
    // `lookup_char_property` resolves the alias, so the display replacement must
    // apply exactly as if the property were the literal `display`.
    let (_eval, buffer_id, snapshot, end) = snapshot_with_aliased_indent_bars_display(true);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );

    let items = collect_items(&mut source);

    assert!(
        matches!(
            &items[0].kind,
            DisplayItemKind::Stretch(stretch)
                if matches!(
                    stretch.as_ref(),
                    DisplayStretch {
                        width: DisplayStretchWidth::Length(DisplayLength::Em(2.0)),
                        ..
                    }
                )
        ),
        "aliased display property must produce the space stretch, got {:?}",
        items[0].kind
    );
    assert_eq!(item_texts(&items), ["b"]);
}

#[test]
fn buffer_display_property_ignores_aliased_key_without_alias_alist() {
    // The SAME `indent-bars-display` property with NO alias configured must be
    // inert: the covered char renders as plain buffer text, never a display
    // replacement. (The property boundary may still split the plain run.)
    let (_eval, buffer_id, snapshot, end) = snapshot_with_aliased_indent_bars_display(false);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items).concat(), "ab");
    assert!(
        !items
            .iter()
            .any(|item| matches!(item.kind, DisplayItemKind::Stretch(_))),
        "unaliased key must not produce a display replacement, got {items:?}"
    );
}

#[test]
fn buffer_mouse_face_is_resolved_over_the_effective_display_face() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("abc");
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(2));
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("face"),
            Value::symbol("bold"),
        );
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("mouse-face"),
            Value::symbol("highlight"),
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let items = std::iter::from_fn(|| source.next_item(&mut context)).collect::<Vec<_>>();

    assert!(items[0].pointer_appearance().is_none());
    let pointer = items[1]
        .pointer_appearance()
        .expect("mouse-face run must retain its alternate paint");
    assert_eq!(items[1].face, RenderFaceRef::FaceId(FaceId::new(7)));
    assert_eq!(pointer.face(), RenderFaceRef::FaceId(FaceId::new(11)));
    assert_eq!(pointer.source().buffer_id(), Some(buffer_id));
    assert_eq!(pointer.source().end_char_index(), 2);
    assert!(items[2].pointer_appearance().is_none());
}

#[test]
fn typed_display_replacement_keeps_underlying_buffer_mouse_face() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    // GNU valid_image_p requires a supported type and a valid source; bare
    // (image) is ignored before replacement/pointer inheritance is reached.
    let image = eval
        .eval_str(r##"'(image :type pbm :data "P1\n1 1\n0\n")"##)
        .expect("read valid one-pixel image");
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("x");
        let range = EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(1));
        buffer.text_props_put_property_in_emacs_byte_range(range, Value::symbol("display"), image);
        buffer.text_props_put_property_in_emacs_byte_range(
            range,
            Value::symbol("mouse-face"),
            Value::symbol("highlight"),
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let item = source
        .next_cursor_item(
            &mut context,
            crate::buffer_source::text_source::BufferTextDisplayReplacementMode::TypedReplacementItem,
        )
        .unwrap();
    let BufferTextCursorItem::DisplayPropertyReplacement(replacement) = item else {
        panic!("expected typed replacement");
    };

    assert_eq!(
        replacement
            .descriptor()
            .pointer_appearance()
            .map(|pointer| pointer.face()),
        Some(RenderFaceRef::FaceId(FaceId::new(11)))
    );
}

#[test]
fn overlay_mouse_face_uses_the_highest_priority_effective_property() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("x");
        for (serial, priority, face) in [(1, 1, "low-mouse"), (2, 20, "high-mouse")] {
            let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
                serial: preserved_overlay_serial(serial as u64),
                plist: Value::NIL,
                buffer: Some(buffer_id),
                start: 0,
                end: 1,
                front_advance: false,
                rear_advance: false,
            });
            buffer.overlays_mut().insert_overlay(overlay);
            buffer
                .overlays_mut()
                .overlay_put(overlay, Value::symbol("priority"), Value::fixnum(priority))
                .unwrap();
            buffer
                .overlays_mut()
                .overlay_put(overlay, Value::symbol("mouse-face"), Value::symbol(face))
                .unwrap();
        }
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let item = source.next_item(&mut context).unwrap();

    assert_eq!(
        item.pointer_appearance().map(|pointer| pointer.face()),
        Some(RenderFaceRef::FaceId(FaceId::new(13)))
    );
}

#[test]
fn an_overlay_category_decides_priority_against_another_overlay() {
    // GNU's `sort_overlays' reads `priority' through `Foverlay_get', so the
    // overlay carrying only a `category' is ordered by that symbol's priority
    // -- 1000 here -- and its face therefore stacks ABOVE the face of the
    // overlay whose own priority is 10. Ordering by the overlay's own plist
    // alone put it below, so redisplay showed the wrong face.
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str("(put 'winning-category 'priority 1000)")
        .expect("category priority");
    eval.eval_str("(put 'winning-category 'face 'category-face)")
        .expect("category face");
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("xy");
        let loser = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(1),
            plist: Value::NIL,
            buffer: Some(buffer_id),
            start: 0,
            end: 2,
            front_advance: false,
            rear_advance: false,
        });
        buffer.overlays_mut().insert_overlay(loser);
        buffer
            .overlays_mut()
            .overlay_put(loser, Value::symbol("priority"), Value::fixnum(10))
            .unwrap();
        buffer
            .overlays_mut()
            .overlay_put(loser, Value::symbol("face"), Value::symbol("own-face"))
            .unwrap();
        let winner = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(2),
            plist: Value::list(vec![
                Value::symbol("category"),
                Value::symbol("winning-category"),
            ]),
            buffer: Some(buffer_id),
            start: 0,
            end: 2,
            front_advance: false,
            rear_advance: false,
        });
        buffer.overlays_mut().insert_overlay(winner);
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer_with_obarray(buffer, eval.variables());

    let faces = crate::neovm_bridge::overlay_faces_at(&snapshot, EmacsBytePos::new(0), None);

    // Ascending precedence: the category's face is last, so it wins.
    assert_eq!(
        faces
            .faces
            .iter()
            .map(|face| format!("{face}"))
            .collect::<Vec<_>>(),
        vec!["own-face".to_string(), "category-face".to_string()]
    );
}

#[test]
fn overlay_mouse_face_resolves_through_its_category() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str("(put 'mouse-face-category 'mouse-face 'highlight)")
        .expect("define category mouse-face");
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("xy");
        let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(1),
            plist: Value::list(vec![
                Value::symbol("category"),
                Value::symbol("mouse-face-category"),
            ]),
            buffer: Some(buffer_id),
            start: 0,
            end: 2,
            front_advance: false,
            rear_advance: false,
        });
        buffer.overlays_mut().insert_overlay(overlay);
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer_with_obarray(buffer, eval.variables());
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let item = source.next_item(&mut context).expect("display item");

    assert_eq!(
        item.pointer_appearance().map(|pointer| pointer.face()),
        Some(RenderFaceRef::FaceId(FaceId::new(11)))
    );
}

#[test]
fn text_mouse_face_category_is_confined_to_its_effective_property_run() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str("(put 'text-mouse-face-category 'mouse-face 'highlight)")
        .expect("define category mouse-face");
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("abcd");
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(1), EmacsBytePos::new(3)),
            Value::symbol("category"),
            Value::symbol("text-mouse-face-category"),
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer_with_obarray(buffer, eval.variables());
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let items = std::iter::from_fn(|| source.next_item(&mut context)).collect::<Vec<_>>();

    assert_eq!(items.len(), 3);
    assert_eq!(
        items
            .iter()
            .map(|item| item.pointer_appearance().is_some())
            .collect::<Vec<_>>(),
        vec![false, true, false]
    );
}

#[test]
fn text_mouse_face_alias_is_confined_to_its_effective_property_run() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let alias_alist = Value::list(vec![Value::list(vec![
        Value::symbol("mouse-face"),
        Value::symbol("alternate-mouse-face"),
    ])]);
    eval.store_variable_by_name("char-property-alias-alist", alias_alist);
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("abcd");
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(1), EmacsBytePos::new(3)),
            Value::symbol("alternate-mouse-face"),
            Value::symbol("highlight"),
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer_with_obarray(buffer, eval.variables());
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let items = std::iter::from_fn(|| source.next_item(&mut context)).collect::<Vec<_>>();

    assert_eq!(items.len(), 3);
    assert_eq!(
        items
            .iter()
            .map(|item| item.pointer_appearance().is_some())
            .collect::<Vec<_>>(),
        vec![false, true, false]
    );
}

#[test]
fn overlay_mouse_face_interrupts_and_then_reveals_text_mouse_face() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("abcd");
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(4)),
            Value::symbol("mouse-face"),
            Value::symbol("highlight"),
        );
        let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(1),
            plist: Value::list(vec![
                Value::symbol("mouse-face"),
                Value::symbol("high-mouse"),
            ]),
            buffer: Some(buffer_id),
            start: 1,
            end: 3,
            front_advance: false,
            rear_advance: false,
        });
        buffer.overlays_mut().insert_overlay(overlay);
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let items = std::iter::from_fn(|| source.next_item(&mut context)).collect::<Vec<_>>();

    assert_eq!(items.len(), 3);
    assert_eq!(
        items
            .iter()
            .map(|item| item.pointer_appearance().map(|pointer| pointer.face()))
            .collect::<Vec<_>>(),
        vec![
            Some(RenderFaceRef::FaceId(FaceId::new(11))),
            Some(RenderFaceRef::FaceId(FaceId::new(13))),
            Some(RenderFaceRef::FaceId(FaceId::new(11))),
        ]
    );
    assert_eq!(
        items
            .iter()
            .map(|item| {
                let source = item.pointer_appearance().unwrap().source();
                (source.start_char_index(), source.end_char_index())
            })
            .collect::<Vec<_>>(),
        vec![(0, 1), (1, 3), (3, 4)]
    );
}

#[test]
fn text_mouse_face_started_before_the_cursor_keeps_its_maximal_source_range() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("abcd");
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(4)),
            Value::symbol("mouse-face"),
            Value::symbol("highlight"),
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::new(2),
        CharPos0::new(3),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let item = source.next_item(&mut context).expect("display item");
    let pointer_source = item.pointer_appearance().expect("mouse-face").source();

    assert_eq!(
        (
            pointer_source.start_char_index(),
            pointer_source.end_char_index()
        ),
        (0, 4)
    );
}

#[test]
fn overlay_mouse_face_started_before_the_cursor_keeps_its_maximal_source_range() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("abcd");
        let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(1),
            plist: Value::list(vec![
                Value::symbol("mouse-face"),
                Value::symbol("highlight"),
            ]),
            buffer: Some(buffer_id),
            start: 0,
            end: 4,
            front_advance: false,
            rear_advance: false,
        });
        buffer.overlays_mut().insert_overlay(overlay);
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::new(2),
        CharPos0::new(3),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let item = source.next_item(&mut context).expect("display item");
    let pointer_source = item.pointer_appearance().expect("mouse-face").source();

    assert_eq!(
        (
            pointer_source.start_char_index(),
            pointer_source.end_char_index()
        ),
        (0, 4)
    );
}

#[test]
fn long_overlay_mouse_face_skips_unrelated_offscreen_overlay_endpoints() {
    use crate::buffer_source::mouse_face::{
        overlay_mouse_face_property_query_count, reset_overlay_mouse_face_property_query_count,
    };

    const BUFFER_LEN: usize = 8_192;
    const CURSOR: usize = BUFFER_LEN / 2;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert(&"x".repeat(BUFFER_LEN));
        let mouse_face = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(1),
            plist: Value::list(vec![
                Value::symbol("mouse-face"),
                Value::symbol("highlight"),
            ]),
            buffer: Some(buffer_id),
            start: 0,
            end: BUFFER_LEN,
            front_advance: false,
            rear_advance: false,
        });
        buffer.overlays_mut().insert_overlay(mouse_face);
        for index in 0..2_000 {
            let start = index * 2;
            let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
                serial: preserved_overlay_serial(index as u64 + 2),
                plist: Value::list(vec![Value::symbol("face"), Value::symbol("bold")]),
                buffer: Some(buffer_id),
                start,
                end: start + 1,
                front_advance: false,
                rear_advance: false,
            });
            buffer.overlays_mut().insert_overlay(overlay);
        }
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let start = CharPos0::new(CURSOR);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        start,
        CharPos0::new(CURSOR + 1),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    reset_overlay_mouse_face_property_query_count();
    let item = source.next_item(&mut context).expect("display item");

    assert!(item.pointer_appearance().is_some());
    assert_eq!(
        overlay_mouse_face_property_query_count(),
        1,
        "a positive mouse-face sweep must prune unrelated offscreen property endpoints"
    );
}

#[test]
fn short_text_mouse_face_does_not_sweep_unrelated_later_overlays() {
    use crate::buffer_source::mouse_face::{
        overlay_mouse_face_property_query_count, reset_overlay_mouse_face_property_query_count,
    };

    const TEXT_START: usize = 2_000;
    const OVERLAY_COUNT: usize = 2_000;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert(&"x".repeat(TEXT_START + OVERLAY_COUNT + 2));
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(
                EmacsBytePos::new(TEXT_START),
                EmacsBytePos::new(TEXT_START + 1),
            ),
            Value::symbol("mouse-face"),
            Value::symbol("highlight"),
        );
        for index in 0..OVERLAY_COUNT {
            let start = TEXT_START + 2 + index;
            let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
                serial: preserved_overlay_serial(index as u64 + 1),
                plist: Value::list(vec![Value::symbol("face"), Value::symbol("bold")]),
                buffer: Some(buffer_id),
                start,
                end: start + 1,
                front_advance: false,
                rear_advance: false,
            });
            buffer.overlays_mut().insert_overlay(overlay);
        }
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let start = CharPos0::new(TEXT_START);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        start,
        CharPos0::new(TEXT_START + 1),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    reset_overlay_mouse_face_property_query_count();
    let item = source.next_item(&mut context).expect("display item");

    assert!(item.pointer_appearance().is_some());
    assert_eq!(
        overlay_mouse_face_property_query_count(),
        0,
        "a one-character text property must bound overlay traversal before later endpoints"
    );
}

#[test]
fn unrelated_property_and_overlay_boundaries_keep_one_mouse_face_extent() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("abcd");
        let whole = EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(4));
        buffer.text_props_put_property_in_emacs_byte_range(
            whole,
            Value::symbol("mouse-face"),
            Value::symbol("highlight"),
        );
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(1), EmacsBytePos::new(2)),
            Value::symbol("face"),
            Value::symbol("bold"),
        );
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(2), EmacsBytePos::new(3)),
            Value::symbol("invisible"),
            Value::T,
        );
        let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(9),
            plist: Value::NIL,
            buffer: Some(buffer_id),
            start: 1,
            end: 3,
            front_advance: false,
            rear_advance: false,
        });
        buffer.overlays_mut().insert_overlay(overlay);
        buffer
            .overlays_mut()
            .overlay_put(
                overlay,
                Value::symbol("help-echo"),
                Value::string("unrelated"),
            )
            .unwrap();
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let items = std::iter::from_fn(|| source.next_item(&mut context)).collect::<Vec<_>>();

    assert!(
        items.len() >= 3,
        "unrelated boundaries should still split display items"
    );
    let expected = items[0].pointer_appearance().cloned().unwrap();
    assert!(
        items
            .iter()
            .all(|item| item.pointer_appearance() == Some(&expected)),
        "pointer identities: {:?}",
        items
            .iter()
            .map(|item| item.pointer_appearance())
            .collect::<Vec<_>>()
    );
}

#[test]
fn absent_mouse_face_does_not_request_an_exact_extent() {
    use crate::buffer_source::mouse_face::{
        reset_text_mouse_face_extent_query_count, text_mouse_face_extent_query_count,
    };

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert(&"x".repeat(200));
        for start in (0..200).step_by(2) {
            buffer.text_props_put_property_in_emacs_byte_range(
                EmacsByteRange::new(EmacsBytePos::new(start), EmacsBytePos::new(start + 1)),
                Value::symbol("face"),
                Value::symbol("bold"),
            );
        }
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    reset_text_mouse_face_extent_query_count();
    let items = std::iter::from_fn(|| source.next_item(&mut context)).collect::<Vec<_>>();

    assert!(items.iter().all(|item| item.pointer_appearance().is_none()));
    assert_eq!(
        text_mouse_face_extent_query_count(),
        0,
        "a nil mouse-face produces no pointer output, so exact extents are unnecessary"
    );
}

#[test]
fn absent_mouse_face_skips_overlay_extent_across_unrelated_empty_overlays() {
    use crate::buffer_source::mouse_face::{
        overlay_mouse_face_sweep_start_count, reset_overlay_mouse_face_sweep_start_count,
    };

    const LINE_COUNT: usize = 4_096;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert(&"x\n".repeat(LINE_COUNT));
        let before_string = Value::string(" ");
        for line in 0..LINE_COUNT {
            let anchor = line * 2;
            let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
                serial: preserved_overlay_serial(line as u64 + 1),
                plist: Value::list(vec![
                    Value::symbol("before-string"),
                    before_string,
                    Value::symbol("git-gutter"),
                    Value::T,
                ]),
                buffer: Some(buffer_id),
                start: anchor,
                end: anchor,
                front_advance: false,
                rear_advance: false,
            });
            buffer.overlays_mut().insert_overlay(overlay);
        }
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let start = CharPos0::new(LINE_COUNT + 1);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        start,
        start.add_len(neovm_core::buffer::CharLen::new(1)),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    reset_overlay_mouse_face_sweep_start_count();
    let item = source.next_item(&mut context).expect("display item");

    assert!(item.pointer_appearance().is_none());
    assert_eq!(
        overlay_mouse_face_sweep_start_count(),
        0,
        "absence is valid through the known display run and must not start an endpoint sweep"
    );
}

#[test]
fn overlay_faces_and_properties_skip_absent_overlay_walks_and_preserve_order_914() {
    use crate::buffer_source::mouse_face::{
        overlay_mouse_face_property_query_count, overlay_mouse_face_sweep_start_count,
        reset_overlay_mouse_face_property_query_count, reset_overlay_mouse_face_sweep_start_count,
    };

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        "(progn
           (put 'ov-face-cat-914 'face 'category-face-914)
           (put 'ov-face-cat-914 'priority 20))",
    )
    .expect("category face/priority");
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    let active_window_id = 77u64;
    let other_window_id = 88u64;
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("abcdef\n");

        // Position 0: only a face-less overlay (must preserve OverlayPresence::Present).
        let faceless_only = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(1),
            plist: Value::list(vec![Value::symbol("magit-section"), Value::T]),
            buffer: Some(buffer_id),
            start: 0,
            end: 1,
            front_advance: false,
            rear_advance: false,
        });
        buffer.overlays_mut().insert_overlay(faceless_only);

        // Position 1: 1 face-bearing overlay + 19 face-less overlays (no mouse-face anywhere).
        for i in 0..19u64 {
            let extra = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
                serial: preserved_overlay_serial(10 + i),
                plist: Value::list(vec![Value::symbol("evaporate"), Value::T]),
                buffer: Some(buffer_id),
                start: 1,
                end: 2,
                front_advance: false,
                rear_advance: false,
            });
            buffer.overlays_mut().insert_overlay(extra);
        }
        let single_face = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(50),
            plist: Value::list(vec![
                Value::symbol("face"),
                Value::symbol("single-face-914"),
            ]),
            buffer: Some(buffer_id),
            start: 1,
            end: 2,
            front_advance: false,
            rear_advance: false,
        });
        buffer.overlays_mut().insert_overlay(single_face);

        // Position 2: multiple face-bearing overlays with priority, category priority,
        // and another-window filter.
        let low = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(60),
            plist: Value::list(vec![
                Value::symbol("face"),
                Value::symbol("low-face-914"),
                Value::symbol("priority"),
                Value::fixnum(10),
            ]),
            buffer: Some(buffer_id),
            start: 2,
            end: 3,
            front_advance: false,
            rear_advance: false,
        });
        let high_cat = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(61),
            plist: Value::list(vec![
                Value::symbol("category"),
                Value::symbol("ov-face-cat-914"),
            ]),
            buffer: Some(buffer_id),
            start: 2,
            end: 3,
            front_advance: false,
            rear_advance: false,
        });
        let wrong_window = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
            serial: preserved_overlay_serial(62),
            plist: Value::list(vec![
                Value::symbol("face"),
                Value::symbol("other-win-face-914"),
                Value::symbol("priority"),
                Value::fixnum(100),
                Value::symbol("window"),
                Value::make_window(other_window_id),
            ]),
            buffer: Some(buffer_id),
            start: 2,
            end: 3,
            front_advance: false,
            rear_advance: false,
        });
        buffer.overlays_mut().insert_overlay(low);
        buffer.overlays_mut().insert_overlay(high_cat);
        buffer.overlays_mut().insert_overlay(wrong_window);
    }

    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer_with_obarray(buffer, eval.variables());

    // Pos 0: face-less overlay yields empty faces but non-empty sources (OverlayPresence::Present).
    let at0 = crate::neovm_bridge::overlay_faces_at(
        &snapshot,
        EmacsBytePos::new(0),
        Some(active_window_id),
    );
    assert!(at0.faces.is_empty());
    assert!(!at0.into_sources(None).is_empty());

    // Pos 1: 1 face-bearing overlay among 20 overlays.
    let at1 = crate::neovm_bridge::overlay_faces_at(
        &snapshot,
        EmacsBytePos::new(1),
        Some(active_window_id),
    );
    assert_eq!(
        at1.faces.iter().map(|v| format!("{v}")).collect::<Vec<_>>(),
        vec!["single-face-914".to_string()]
    );

    // Pos 2: ascending GNU priority order with category priority and window filtering.
    let at2 = crate::neovm_bridge::overlay_faces_at(
        &snapshot,
        EmacsBytePos::new(2),
        Some(active_window_id),
    );
    assert_eq!(
        at2.faces.iter().map(|v| format!("{v}")).collect::<Vec<_>>(),
        vec!["low-face-914".to_string(), "category-face-914".to_string()]
    );
    drop(snapshot);
    drop(eval);

    // Buffer without `category` or `mouse-face` on any overlay: cursor walk over
    // pos 1 (20 overlays) must perform 0 mouse-face overlay queries/sweeps.
    let mut eval_no_cat = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buf2_id = eval_no_cat.buffer_manager().current_buffer().unwrap().id();
    {
        let buf2 = eval_no_cat.buffer_manager_mut().get_mut(buf2_id).unwrap();
        buf2.insert("ab\n");
        for i in 0..20u64 {
            let ov = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
                serial: preserved_overlay_serial(100 + i),
                plist: Value::list(vec![Value::symbol("face"), Value::symbol("bold")]),
                buffer: Some(buf2_id),
                start: 0,
                end: 2,
                front_advance: false,
                rear_advance: false,
            });
            buf2.overlays_mut().insert_overlay(ov);
        }
    }
    let buf2 = eval_no_cat.buffer_manager().get(buf2_id).unwrap();
    let snap2 = LayoutBufferSnapshot::from_buffer(buf2);
    let mut source = BufferTextSourceCursor::new(
        buf2_id,
        &snap2,
        CharPos0::ZERO,
        buf2.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    reset_overlay_mouse_face_property_query_count();
    reset_overlay_mouse_face_sweep_start_count();
    let items = std::iter::from_fn(|| source.next_item(&mut context)).collect::<Vec<_>>();
    assert!(!items.is_empty());
    assert_eq!(
        overlay_mouse_face_property_query_count(),
        0,
        "face-only overlays must not trigger per-overlay mouse-face property queries"
    );
    assert_eq!(
        overlay_mouse_face_sweep_start_count(),
        0,
        "face-only overlays must not start mouse-face overlay sweeps"
    );
}

#[test]
fn distinct_mouse_face_extents_keep_distinct_identities() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("abcd");
        for (start, end, face) in [(0, 2, "highlight"), (2, 4, "low-mouse")] {
            buffer.text_props_put_property_in_emacs_byte_range(
                EmacsByteRange::new(EmacsBytePos::new(start), EmacsBytePos::new(end)),
                Value::symbol("mouse-face"),
                Value::symbol(face),
            );
        }
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let items = std::iter::from_fn(|| source.next_item(&mut context)).collect::<Vec<_>>();

    assert_eq!(items.len(), 2);
    assert_ne!(items[0].pointer_appearance(), items[1].pointer_appearance());
}

#[test]
fn cons_priority_uses_gnu_primary_before_nested_subpriority() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("abcd");
        for (serial, start, end, priority, face) in [
            (
                1,
                0,
                4,
                Value::cons(Value::fixnum(10), Value::fixnum(0)),
                "low-mouse",
            ),
            (
                2,
                1,
                3,
                Value::cons(Value::fixnum(5), Value::fixnum(999)),
                "high-mouse",
            ),
        ] {
            let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
                serial: preserved_overlay_serial(serial as u64),
                plist: Value::NIL,
                buffer: Some(buffer_id),
                start,
                end,
                front_advance: false,
                rear_advance: false,
            });
            buffer.overlays_mut().insert_overlay(overlay);
            buffer
                .overlays_mut()
                .overlay_put(overlay, Value::symbol("priority"), priority)
                .unwrap();
            buffer
                .overlays_mut()
                .overlay_put(overlay, Value::symbol("mouse-face"), Value::symbol(face))
                .unwrap();
        }
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let items = std::iter::from_fn(|| source.next_item(&mut context)).collect::<Vec<_>>();

    let expected = items[0].pointer_appearance().cloned().unwrap();
    assert_eq!(expected.face(), RenderFaceRef::FaceId(FaceId::new(12)));
    assert!(
        items
            .iter()
            .all(|item| item.pointer_appearance() == Some(&expected))
    );
}

#[test]
fn nested_equal_priority_overlay_owns_only_its_effective_segment() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("abcd");
        for (serial, start, end, face) in [(1, 0, 4, "low-mouse"), (2, 1, 3, "high-mouse")] {
            let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
                serial: preserved_overlay_serial(serial as u64),
                plist: Value::NIL,
                buffer: Some(buffer_id),
                start,
                end,
                front_advance: false,
                rear_advance: false,
            });
            buffer.overlays_mut().insert_overlay(overlay);
            buffer
                .overlays_mut()
                .overlay_put(overlay, Value::symbol("priority"), Value::fixnum(5))
                .unwrap();
            buffer
                .overlays_mut()
                .overlay_put(overlay, Value::symbol("mouse-face"), Value::symbol(face))
                .unwrap();
        }
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let items = std::iter::from_fn(|| source.next_item(&mut context)).collect::<Vec<_>>();
    let faces = items
        .iter()
        .map(|item| item.pointer_appearance().unwrap().face())
        .collect::<Vec<_>>();

    assert_eq!(
        faces,
        vec![
            RenderFaceRef::FaceId(FaceId::new(12)),
            RenderFaceRef::FaceId(FaceId::new(13)),
            RenderFaceRef::FaceId(FaceId::new(12)),
        ]
    );
    assert_ne!(items[0].pointer_appearance(), items[2].pointer_appearance());
}

#[test]
fn equal_priority_tie_and_nil_overlay_match_shared_gnu_selection() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
        buffer.insert("xy");
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(2)),
            Value::symbol("mouse-face"),
            Value::symbol("highlight"),
        );
        for (serial, value) in [
            (10, Value::symbol("low-mouse")),
            (11, Value::symbol("high-mouse")),
            (12, Value::NIL),
        ] {
            let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
                serial: preserved_overlay_serial(serial as u64),
                plist: Value::NIL,
                buffer: Some(buffer_id),
                start: 0,
                end: 2,
                front_advance: false,
                rear_advance: false,
            });
            buffer.overlays_mut().insert_overlay(overlay);
            buffer
                .overlays_mut()
                .overlay_put(overlay, Value::symbol("priority"), Value::fixnum(7))
                .unwrap();
            buffer
                .overlays_mut()
                .overlay_put(overlay, Value::symbol("mouse-face"), value)
                .unwrap();
        }
    }
    let buffer = eval.buffer_manager().get(buffer_id).unwrap();
    let selected = buffer
        .overlays()
        .highest_priority_overlay_at_emacs_byte_pos(
            EmacsBytePos::new(0),
            Value::symbol("mouse-face"),
        )
        .unwrap();
    let selected_value = buffer
        .overlays()
        .overlay_get_named(selected, Value::symbol("mouse-face"))
        .unwrap();
    let expected = match selected_value.as_bare_symbol_name() {
        Some("low-mouse") => FaceId::new(12),
        Some("high-mouse") => FaceId::new(13),
        other => panic!("unexpected selected mouse face: {other:?}"),
    };
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let item = source.next_item(&mut context).unwrap();

    assert_eq!(
        item.pointer_appearance().unwrap().face(),
        RenderFaceRef::FaceId(expected)
    );
}

#[test]
fn lisp_string_mouse_face_survives_display_replacement_mapping() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = Value::string_with_text_properties(
        "xy",
        vec![StringTextPropertyRun {
            start: 0,
            end: 2,
            plist: Value::list(vec![
                Value::symbol("mouse-face"),
                Value::symbol("highlight"),
            ]),
        }],
    );
    let mut source = LispStringSourceCursor::new(
        41,
        value,
        RenderFaceRef::FaceId(FaceId::new(3)),
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
    )
    .expect("string source");
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let item = source.next_item(&mut context).expect("mouse-face item");
    let pointer = item
        .pointer_appearance()
        .expect("string property must publish pointer appearance");
    assert_eq!(pointer.face(), RenderFaceRef::FaceId(FaceId::new(11)));
    assert_eq!(pointer.source().source_id(), Some(DisplaySourceId::new(41)));
    assert_eq!(pointer.source().end_char_index(), 2);
}

#[test]
fn overlay_string_mouse_faces_are_scoped_to_the_overlay_occurrence() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = Value::string_with_text_properties(
        "xy",
        vec![StringTextPropertyRun {
            start: 0,
            end: 2,
            plist: Value::list(vec![
                Value::symbol("mouse-face"),
                Value::symbol("highlight"),
            ]),
        }],
    );
    let pointer_for = |overlay_id, kind| {
        let mut source = LispStringSourceCursor::new(
            1,
            value,
            RenderFaceRef::FaceId(FaceId::new(3)),
            LispStringSourceOrigin::OverlayString { overlay_id, kind },
            StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
        )
        .expect("overlay string source");
        let mut resolver = SymbolFaceResolver;
        let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
        source
            .next_item(&mut context)
            .and_then(|item| item.pointer_appearance().cloned())
            .expect("overlay string mouse face")
    };

    let before = pointer_for(Value::fixnum(10), OverlayStringKind::Before);
    let before_fragment = pointer_for(Value::fixnum(10), OverlayStringKind::Before);
    let after = pointer_for(Value::fixnum(10), OverlayStringKind::After);
    let other_overlay = pointer_for(Value::fixnum(11), OverlayStringKind::Before);

    assert_eq!(before, before_fragment);
    assert_ne!(before, after);
    assert_ne!(before, other_overlay);

    // Row production may copy captured pointer metadata on a worker. Verify
    // the production string-source capture preserves each occurrence in the
    // published glyph identity, without needing an evaluator on that thread.
    let metadata = std::thread::spawn(move || {
        [before, after, other_overlay]
            .map(|appearance| appearance.glyph_metadata().expect("resolved mouse face"))
    })
    .join()
    .expect("captured metadata can be consumed without an evaluator");
    for (actual, overlay, after) in [
        (metadata[0], 10, false),
        (metadata[1], 10, true),
        (metadata[2], 11, false),
    ] {
        assert_eq!(actual.face_id, FaceId::new(11));
        assert_eq!(actual.source.range_start, 0);
        assert_eq!(actual.source.range_end, 2);
        assert_eq!(
            actual.source.occurrence,
            neomacs_display_protocol::glyph_matrix::GlyphPointerOccurrenceIdentity::OverlayString {
                overlay_id: Value::fixnum(overlay).bits() as u64,
                after,
            },
        );
    }
}

#[test]
fn display_replacement_string_mouse_faces_are_scoped_to_the_buffer_anchor() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = Value::string_with_text_properties(
        "xy",
        vec![StringTextPropertyRun {
            start: 0,
            end: 2,
            plist: Value::list(vec![
                Value::symbol("mouse-face"),
                Value::symbol("highlight"),
            ]),
        }],
    );
    let pointer_for = |anchor| {
        let replacement_source = BufferDisplayReplacementSource::new(
            BufferId(7),
            CharPos0::new(anchor),
            EmacsBytePos::new(anchor),
        );
        let mut source = BufferDisplayReplacementStringRequest::new(1, value, replacement_source)
            .into_source(
                FaceId::new(3),
                StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
            )
            .expect("replacement string source");
        let mut resolver = SymbolFaceResolver;
        let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
        source
            .next_item(&mut context)
            .and_then(|item| item.pointer_appearance().cloned())
            .expect("replacement string mouse face")
    };

    assert_eq!(pointer_for(4), pointer_for(4));
    assert_ne!(pointer_for(4), pointer_for(9));
}

#[test]
fn buffer_text_source_cursor_renders_explicit_composition_property_replacement() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("* H");
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(0));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("composition"),
            Value::list(vec![
                Value::fixnum(0),
                Value::fixnum(1),
                Value::vector(vec![Value::fixnum('◉' as i64)]),
            ]),
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["◉", " H"]);
    assert_eq!(
        items[0].span.end,
        DisplaySourcePosition::buffer(buffer_id, CharPos0::new(1), EmacsBytePos::new(1))
    );
}

#[test]
fn buffer_text_source_cursor_renders_org_superstar_composition_property() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("* H");
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(0));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        let org_superstar_composition = Value::cons(
            Value::cons(Value::fixnum(1), Value::fixnum('○' as i64)),
            Value::NIL,
        );
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("composition"),
            org_superstar_composition,
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["○", " H"]);
    assert_eq!(
        items[0].span.end,
        DisplaySourcePosition::buffer(buffer_id, CharPos0::new(1), EmacsBytePos::new(1))
    );
}

#[test]
fn buffer_text_source_cursor_resolves_face_property_runs() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("abc");
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(2));
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("face"),
            Value::symbol("bold"),
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let mut items = Vec::new();
    while let Some(item) = source.next_item(&mut context) {
        items.push(item);
    }

    assert_eq!(item_texts(&items), ["a", "b", "c"]);
    assert_eq!(items[0].face, RenderFaceRef::FaceId(FaceId::new(3)));
    assert_eq!(items[1].face, RenderFaceRef::FaceId(FaceId::new(7)));
    assert_eq!(items[2].face, RenderFaceRef::FaceId(FaceId::new(3)));
}

#[test]
fn buffer_text_source_cursor_pushes_display_string_replacement_source() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("axb");
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(2));
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("display"),
            Value::string("YZ"),
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["a", "YZ", "b"]);
    assert!(matches!(
        items[1].kind,
        DisplayItemKind::SourceMappedText(_)
    ));
    assert_eq!(
        items[1].span.start,
        DisplaySourcePosition::buffer(buffer_id, CharPos0::new(1), EmacsBytePos::new(1))
    );
    assert_eq!(
        items[1].span.end,
        DisplaySourcePosition::buffer(buffer_id, CharPos0::new(2), EmacsBytePos::new(2))
    );
}

#[test]
fn buffer_text_source_cursor_emits_propertized_display_string_as_atomic_replacement() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("axb");
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(2));
        let replacement = Value::string_with_text_properties(
            "YZ",
            vec![StringTextPropertyRun {
                start: 0,
                end: 1,
                plist: Value::list(vec![Value::symbol("face"), Value::symbol("bold")]),
            }],
        );
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("display"),
            replacement,
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut context = DisplaySourceContext::empty();
    let mut source_consumption = BufferSourceConsumptionState::new(0);
    let mut position = DisplaySourceTextPosition::new(0, 0);

    let Some(first) =
        source_consumption.next_source_consumption_item(&mut source, &mut context, &mut position)
    else {
        panic!("expected leading text step");
    };
    let first = first.into_renderable().expect("leading renderable item");
    let end_charpos = first.end_charpos();
    let (_, first_item) = first.into_test_render_parts().expect("render parts");
    assert_eq!(item_texts(std::slice::from_ref(&first_item)), ["a"]);
    position = DisplaySourceTextPosition::new(position.byte_idx(), end_charpos);

    let Some(replacement_item) =
        source_consumption.next_source_consumption_item(&mut source, &mut context, &mut position)
    else {
        panic!("expected atomic replacement string item");
    };
    let BufferSourceConsumedItem::DisplayPropertyReplacement(replacement) = replacement_item else {
        panic!("expected replacement item kind");
    };

    assert_eq!(replacement.start_byte_idx(0), Some(1));
    assert_eq!(replacement.start_charpos(), 1);
    assert_eq!(replacement.descriptor().resume_charpos(), 2);
    assert_eq!(
        replacement
            .descriptor()
            .classification()
            .replacement_spec()
            .as_utf8_str(),
        Some("YZ")
    );
}

#[test]
fn buffer_text_source_cursor_emits_display_space_as_atomic_replacement() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    let display_space = Value::list(vec![
        Value::symbol("space"),
        Value::keyword(":width"),
        Value::fixnum(2),
    ]);
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("axb");
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(2));
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("display"),
            display_space,
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut context = DisplaySourceContext::empty();
    let mut source_consumption = BufferSourceConsumptionState::new(0);
    let mut position = DisplaySourceTextPosition::new(0, 0);

    let Some(first) =
        source_consumption.next_source_consumption_item(&mut source, &mut context, &mut position)
    else {
        panic!("expected leading text step");
    };
    let first = first.into_renderable().expect("leading renderable item");
    let end_charpos = first.end_charpos();
    let (_, first_item) = first.into_test_render_parts().expect("render parts");
    assert_eq!(item_texts(std::slice::from_ref(&first_item)), ["a"]);
    position = DisplaySourceTextPosition::new(position.byte_idx(), end_charpos);

    let Some(replacement_item) =
        source_consumption.next_source_consumption_item(&mut source, &mut context, &mut position)
    else {
        panic!("expected atomic display space item");
    };
    let BufferSourceConsumedItem::DisplayPropertyReplacement(replacement) = replacement_item else {
        panic!("expected replacement item kind");
    };

    assert_eq!(replacement.start_byte_idx(0), Some(1));
    assert_eq!(replacement.start_charpos(), 1);
    assert_eq!(replacement.descriptor().resume_charpos(), 2);
    assert!(matches!(
        replacement.descriptor().classification().replacement(),
        Some(DisplayReplacementProperty::Stretch(_))
    ));
}

#[test]
fn buffer_text_source_consumption_keeps_plain_text_run_renderable() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("abc");
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        buffer.total_char_end_pos(),
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut context = DisplaySourceContext::empty();
    let mut source_consumption = BufferSourceConsumptionState::new(0);
    let mut position = DisplaySourceTextPosition::new(0, 0);

    let consumed = source_consumption
        .next_source_consumption_item(&mut source, &mut context, &mut position)
        .expect("renderable text run");
    let renderable = consumed.into_renderable().expect("renderable item");
    let (_, item) = renderable.into_test_render_parts().expect("render parts");

    assert_eq!(item_texts(&[item]), ["abc"]);
    assert_eq!(position, DisplaySourceTextPosition::new(3, 0));
}

#[test]
fn buffer_text_source_cursor_reports_nested_replacement_source_position() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("x");
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(0));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        let replacement = Value::string_with_text_properties(
            "YZ",
            vec![StringTextPropertyRun {
                start: 0,
                end: 1,
                plist: Value::list(vec![Value::symbol("face"), Value::symbol("bold")]),
            }],
        );
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("display"),
            replacement,
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);

    let item = source
        .next_item(&mut context)
        .expect("first replacement item");

    assert_eq!(
        item.kind,
        DisplayItemKind::SourceMappedText(DisplaySourceMappedText::from_string_run(
            "Y",
            DisplaySourcePosition::lisp_string(1, 0, 0),
        ))
    );
    assert_eq!(
        item.span.start,
        DisplaySourcePosition::buffer(buffer_id, CharPos0::new(0), EmacsBytePos::new(0))
    );
    assert_eq!(
        item.span.end,
        DisplaySourcePosition::buffer(buffer_id, CharPos0::new(1), EmacsBytePos::new(1))
    );
    assert!(matches!(
        source.source_position(),
        DisplaySourcePosition::LispString { char_index: 1, .. }
    ));
}

#[test]
fn buffer_text_source_cursor_emits_explicit_newline_row_breaks() {
    let (buffer_id, snapshot, end) = snapshot_with_text("a\nb");
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["a", "b"]);
    assert!(matches!(items[1].kind, DisplayItemKind::RowBreak(_)));
}

#[test]
fn buffer_text_source_cursor_emits_control_and_glyphless_items() {
    let (buffer_id, snapshot, end) = snapshot_with_text("a\u{0001}\u{200b}b");
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(3)),
    );

    let items = collect_items(&mut source);

    assert_eq!(item_texts(&items), ["a", "b"]);
    assert_eq!(
        items[1].kind,
        DisplayItemKind::ControlChar { ch: '\u{0001}' }
    );
    assert_eq!(
        items[2].kind,
        DisplayItemKind::Glyphless(DisplayGlyphless {
            ch: '\u{200b}',
            method: GlyphlessMethod::ZeroWidth,
        })
    );
}

#[test]
fn typed_buffer_source_events_match_expected_plain_text_coordinates() {
    let text = "abc\ndef\tghi\n";
    let (buffer_id, snapshot, end) = snapshot_with_text(text);
    let mut cursor = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::Inherit,
    );
    let mut context = DisplaySourceContext::empty();

    let mut typed = Vec::new();
    let mut byte_offset = 0usize;
    let mut charpos = 0i64;
    while let Some(item) = cursor.next_item(&mut context) {
        match item.kind {
            DisplayItemKind::TextRun(run) => {
                for ch in run.text.chars() {
                    typed.push((ch, byte_offset, charpos));
                    byte_offset += ch.len_utf8();
                    charpos += 1;
                }
            }
            DisplayItemKind::RowBreak(_) => {
                typed.push(('\n', byte_offset, charpos));
                byte_offset += 1;
                charpos += 1;
            }
            DisplayItemKind::ControlChar { ch }
            | DisplayItemKind::Glyphless(DisplayGlyphless { ch, .. }) => {
                typed.push((ch, byte_offset, charpos));
                byte_offset += ch.len_utf8();
                charpos += 1;
            }
            other => panic!("unexpected display item for plain text: {:?}", other),
        }
    }

    assert_eq!(typed, expected_source_coords(text));
}

#[test]
fn typed_buffer_source_events_match_expected_control_and_glyphless_coordinates() {
    let text = "abc\u{0001}def\u{200b}ghi\n";
    let (buffer_id, snapshot, end) = snapshot_with_text(text);
    let mut cursor = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::Inherit,
    );
    let mut context = DisplaySourceContext::empty();

    let mut typed = Vec::new();
    let mut byte_offset = 0usize;
    let mut charpos = 0i64;
    while let Some(item) = cursor.next_item(&mut context) {
        match item.kind {
            DisplayItemKind::TextRun(run) => {
                for ch in run.text.chars() {
                    typed.push((ch, byte_offset, charpos));
                    byte_offset += ch.len_utf8();
                    charpos += 1;
                }
            }
            DisplayItemKind::RowBreak(_) => {
                typed.push(('\n', byte_offset, charpos));
                byte_offset += 1;
                charpos += 1;
            }
            DisplayItemKind::ControlChar { ch }
            | DisplayItemKind::Glyphless(DisplayGlyphless { ch, .. }) => {
                typed.push((ch, byte_offset, charpos));
                byte_offset += ch.len_utf8();
                charpos += 1;
            }
            other => panic!("unexpected display item: {:?}", other),
        }
    }

    assert_eq!(typed, expected_source_coords(text));
}

#[test]
fn typed_buffer_source_events_match_expected_face_property_coordinates() {
    let text = "abc\ndef\n";
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert(text);
        let start = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(1));
        let end = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(3));
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("face"),
            Value::symbol("bold"),
        );
    }
    let buffer = eval.buffer_manager().get(buffer_id).expect("buffer");
    let end = buffer.total_char_end_pos();
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);

    let mut cursor = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::Inherit,
    );
    let mut context = DisplaySourceContext::empty();

    let mut typed = Vec::new();
    let mut byte_offset = 0usize;
    let mut charpos = 0i64;
    while let Some(item) = cursor.next_item(&mut context) {
        match item.kind {
            DisplayItemKind::TextRun(run) => {
                for ch in run.text.chars() {
                    typed.push((ch, byte_offset, charpos));
                    byte_offset += ch.len_utf8();
                    charpos += 1;
                }
            }
            DisplayItemKind::RowBreak(_) => {
                typed.push(('\n', byte_offset, charpos));
                byte_offset += 1;
                charpos += 1;
            }
            DisplayItemKind::ControlChar { ch }
            | DisplayItemKind::Glyphless(DisplayGlyphless { ch, .. }) => {
                typed.push((ch, byte_offset, charpos));
                byte_offset += ch.len_utf8();
                charpos += 1;
            }
            other => panic!("unexpected display item: {:?}", other),
        }
    }

    assert_eq!(typed, expected_source_coords(text));
}

#[test]
fn line_spacing_uses_gnu_numeric_and_cons_scaling_rules() {
    use crate::display_item::{DisplayLineSpacingPolicy, DisplayLineSpacingReference};

    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let float = DisplayLineSpacingPolicy::from_property(Some(Value::make_float(2.0)));
    assert_eq!(float.resolve(13.0, 0.0), 26.0);

    let current = DisplayLineSpacingPolicy::from_property(Some(Value::cons(
        Value::NIL,
        Value::make_float(1.5),
    )));
    assert_eq!(current.resolve(12.0, 0.0), 18.0);
    assert!(matches!(
        current,
        DisplayLineSpacingPolicy::Scale {
            reference: DisplayLineSpacingReference::Current,
            ..
        }
    ));

    let named = DisplayLineSpacingPolicy::from_property(Some(Value::cons(
        Value::symbol("mode-line"),
        Value::fixnum(3),
    )));
    assert_eq!(named.resolve(10.0, 0.0), 30.0);
    assert!(matches!(
        named,
        DisplayLineSpacingPolicy::Scale {
            reference: DisplayLineSpacingReference::Named(face),
            ..
        } if face.is_bare_symbol_named("mode-line")
    ));
}

#[test]
fn character_source_reuses_property_boundaries_and_recovers_after_rewinds() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
    buffer.insert(&"é".repeat(32));
    buffer.text_props_put_property_in_emacs_byte_range(
        EmacsByteRange::new(EmacsBytePos::new(16), EmacsBytePos::new(32)),
        Value::symbol("test-stop"),
        Value::T,
    );
    let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
        serial: preserved_overlay_serial(1),
        plist: Value::NIL,
        buffer: Some(buffer_id),
        start: 24,
        end: 48,
        front_advance: false,
        rear_advance: false,
    });
    buffer.overlays_mut().insert_overlay(overlay);
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let end = CharPos0::new(32);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(1)),
    );
    source.request_char_granularity_until(end);
    assert_eq!(collect_items(&mut source).len(), 32);
    // Stops at characters 8,12,16,24,32, despite one-character production.
    assert_eq!(source.property_boundary_queries(), 5);
    let mut context = DisplaySourceContext::empty();
    source.rewind_for_word_wrap_to(DisplaySourceResumeCursor::BeforeOverlayStrings(
        DisplaySourceTextPosition::new(4, 2),
    ));
    let replay = source.next_item(&mut context).unwrap();
    assert_eq!(
        replay.span.start,
        DisplaySourcePosition::buffer(buffer_id, CharPos0::new(2), EmacsBytePos::new(4))
    );
    assert_eq!(source.property_boundary_queries(), 6);
    source.next_item(&mut context).unwrap();
    assert_eq!(source.property_boundary_queries(), 6);
    source.reset_to(CharPos0::new(20));
    source.next_item(&mut context).unwrap();
    assert_eq!(source.property_boundary_queries(), 7);
    source.reset_to(CharPos0::new(24));
    source.next_item(&mut context).unwrap();
    assert_eq!(source.property_boundary_queries(), 8);
}

#[test]
fn text_source_reuses_overlay_boundary_across_frequent_text_property_changes() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
    // 40 ASCII chars with 2-char alternating text-property runs (20 runs),
    // and one overlay spanning [24..40).
    buffer.insert(&"ab".repeat(20));
    for idx in (0..40).step_by(2) {
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(idx), EmacsBytePos::new(idx + 2)),
            Value::symbol("test-lane"),
            Value::fixnum((idx / 2) as i64),
        );
    }
    let overlay = Value::make_overlay(neovm_core::heap_types::OverlayDataInit {
        serial: preserved_overlay_serial(1),
        plist: Value::NIL,
        buffer: Some(buffer_id),
        start: 24,
        end: 40,
        front_advance: false,
        rear_advance: false,
    });
    buffer.overlays_mut().insert_overlay(overlay);
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let end = CharPos0::new(40);
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::FaceId(FaceId::new(1)),
    );
    let items = collect_items(&mut source);
    assert_eq!(items.len(), 20);
    // 20 text-property runs trigger 20 property-boundary queries,
    // but the overlay B+ tree is queried only twice: once at 0 (-> 24) and
    // once at 24 (-> 40).
    assert_eq!(source.property_boundary_queries(), 20);
    assert_eq!(source.overlay_boundary_queries(), 2);
}

#[test]
fn character_source_reuses_decoded_text_without_extracting_ranges() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    let buffer = eval.buffer_manager_mut().get_mut(buffer_id).unwrap();
    let text = "aé中🦀".repeat(32);
    buffer.insert(&text);
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let end = buffer.total_char_end_pos();
    let mut source = BufferTextSourceCursor::new(
        buffer_id,
        &snapshot,
        CharPos0::ZERO,
        end,
        RenderFaceRef::Inherit,
    );
    source.request_char_granularity_until(end);
    let items = collect_items(&mut source);
    assert_eq!(items.len(), text.chars().count());
    let mut actual = String::new();
    let mut byte = 0;
    for (index, item) in items.into_iter().enumerate() {
        let DisplayItemKind::TextRun(run) = item.kind else {
            panic!("ordinary character must remain a text run");
        };
        assert_eq!(run.text.chars().count(), 1);
        assert_eq!(
            item.span.start,
            DisplaySourcePosition::buffer(buffer_id, CharPos0::new(index), EmacsBytePos::new(byte))
        );
        byte += run.text.len();
        assert_eq!(
            item.span.end,
            DisplaySourcePosition::buffer(
                buffer_id,
                CharPos0::new(index + 1),
                EmacsBytePos::new(byte)
            )
        );
        actual.push_str(&run.text);
    }
    assert_eq!(actual, text);
    assert_eq!(source.text_slice_queries(), 0);
    assert!(
        source.byte_position_queries() <= 2,
        "sequential character production repeated {} coordinate translations",
        source.byte_position_queries()
    );
}

#[test]
fn character_source_keeps_narrowed_byte_coordinates_after_lookahead_and_rewinds() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let id = eval.buffer_manager().current_buffer().unwrap().id();
    let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
    buffer.insert("é中🦀alphaé中🦀omega");
    let start = CharPos0::new(2);
    let end = CharPos0::new(11);
    let start_byte = buffer.char_pos_to_emacs_byte_pos_clamped(start);
    let end_byte = buffer.char_pos_to_emacs_byte_pos_clamped(end);
    buffer.narrow_to_emacs_byte_range(EmacsByteRange::new(start_byte, end_byte));
    let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
    let mut source = BufferTextSourceCursor::new(id, &snapshot, start, end, RenderFaceRef::Inherit);
    for index in [2, 3, 10, 5, 2, 8, 9, 4] {
        let position = CharPos0::new(index);
        assert!(source.char_at(position).is_some());
        source.reset_to(position);
        assert_eq!(
            source.source_position(),
            DisplaySourcePosition::buffer(
                id,
                position,
                buffer.char_pos_to_emacs_byte_pos_clamped(position)
            )
        );
        source.reset_to(CharPos0::new(index + 1));
        assert_eq!(
            source.source_position(),
            DisplaySourcePosition::buffer(
                id,
                CharPos0::new(index + 1),
                buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(index + 1))
            )
        );
    }
    assert_eq!(source.char_at(end), None);
}

#[test]
fn after_overlay_resume_without_an_insertion_preserves_fresh_box_start() {
    use crate::display_source::DisplaySourceResumeCursor;
    use neomacs_display_protocol::face::BoxVerticalEdges;

    let (id, snapshot, end) = snapshot_with_text("boxed");
    let boxed = RenderFaceRef::FaceId(FaceId::new(3));
    let mut resolver = BoxedFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let mut fresh = BufferTextSourceCursor::new(id, &snapshot, CharPos0::ZERO, end, boxed);
    let expected = fresh.next_item(&mut context).expect("fresh boxed text");
    assert_eq!(expected.box_vertical_edges, BoxVerticalEdges::Both);

    let mut resumed = BufferTextSourceCursor::new(id, &snapshot, CharPos0::ZERO, end, boxed);
    resumed
        .next_item(&mut context)
        .expect("consume past target");
    // AFTER is a source seating, not evidence that an insertion existed.
    // Falsely marking this no-overlay anchor as consumed would suppress the
    // boxed source's left terminal even though no string ever painted it.
    resumed.rewind_for_word_wrap_to(DisplaySourceResumeCursor::AfterOverlayStrings(
        DisplaySourceTextPosition::new(0, 0),
    ));
    let actual = resumed.next_item(&mut context).expect("resumed boxed text");
    assert_eq!(
        actual.box_vertical_edges,
        BoxVerticalEdges::Both,
        "no insertion has consumed the boxed run's left cap"
    );
    assert_eq!(
        actual, expected,
        "AFTER seating preserves fresh emitted topology"
    );
}

/// `consume_until_line_break` skips an ASCII run in one step; it must land
/// where the per-character walk lands, on ASCII and multibyte lines, with and
/// without a newline, after a broken lead byte, and from a position past the
/// end of the text.
#[test]
fn consume_until_line_break_matches_the_per_char_walk() {
    fn per_char(
        mut position: DisplaySourceTextPosition,
        text: EmacsTextSlice<'_>,
    ) -> (bool, usize, i64) {
        while position.byte_idx() < text.len() {
            let Some(source_char) = position.consume_step_char(text) else {
                break;
            };
            if source_char.ch() == '\n' {
                return (true, position.byte_idx(), position.charpos());
            }
        }
        (false, position.byte_idx(), position.charpos())
    }

    let long_ascii = [vec![b'a'; 5000], b"\nshort\n".to_vec()].concat();
    let long_mixed = [
        vec![b'a'; 5000],
        "é\n".as_bytes().to_vec(),
        b"tail\n".to_vec(),
    ]
    .concat();
    let texts: [&[u8]; 10] = [
        b"",
        b"abc",
        b"abc\ndef\n",
        "aé\nbc".as_bytes(),
        "αβγ".as_bytes(),
        b"\n\nx",
        "abcé".as_bytes(),
        b"ab\xc3\ncd\n",
        &long_ascii,
        &long_mixed,
    ];
    for storage in [EmacsTextStorage::Multibyte, EmacsTextStorage::Unibyte] {
        for raw in texts {
            let text = EmacsTextSlice::new(raw, storage);
            let starts: Vec<usize> = if text.len() > 100 {
                // The long runs cross the bulk-scan threshold; the interesting
                // starts are the edges and the first byte past the threshold.
                [
                    0,
                    1,
                    4095,
                    4096,
                    5000,
                    text.len() - 2,
                    text.len(),
                    text.len() + 1,
                ]
                .into_iter()
                .filter(|start| *start <= text.len() + 1)
                .collect()
            } else {
                (0..=text.len() + 1).collect()
            };
            for byte_idx in starts {
                let start = DisplaySourceTextPosition::new(byte_idx, 40);
                let mut position = start;
                let found = position.consume_until_line_break(text);
                assert_eq!(
                    (found, position.byte_idx(), position.charpos()),
                    per_char(start, text),
                    "storage {storage:?} text from byte {byte_idx}"
                );
            }
        }
    }
}

// Unlike an owned-getter unit row, these budgets surround the real source
// constructor AND full consumption, so deferring a copy to next_item is caught.
fn r2_display_interval_count() -> i64 {
    use neovm_value::tagged::gc::MemoryUseCountSlot;
    Value::memory_use_counts_snapshot()[MemoryUseCountSlot::Intervals.index()]
}

fn r2_alternating_display_string(interval_count: usize) -> Value {
    let faces = [
        Value::symbol("bold"),
        Value::symbol("font-lock-string-face"),
    ];
    let value = Value::string_with_text_properties(
        "x".repeat(interval_count),
        (0..interval_count)
            .map(|index| StringTextPropertyRun {
                start: index,
                end: index + 1,
                plist: Value::list(vec![Value::symbol("face"), faces[index & 1]]),
            })
            .collect(),
    );
    assert_eq!(
        neovm_core::emacs_core::value::borrow_string_text_properties_table_for_value(value)
            .expect("alternating display properties")
            .interval_plist_runs_for_test()
            .len(),
        interval_count,
        "fixture intervals must not normalize away"
    );
    value
}

fn r2_consume_alternating_display_items(
    mut next: impl FnMut() -> Option<DisplayItem>,
    interval_count: usize,
) {
    for index in 0..interval_count {
        let item = next().expect("every source character must be emitted");
        assert_eq!(
            item.span.start,
            DisplaySourcePosition::lisp_string(71, index, index)
        );
        assert_eq!(
            item.span.end,
            DisplaySourcePosition::lisp_string(71, index + 1, index + 1)
        );
        assert_eq!(
            item.face,
            RenderFaceRef::FaceId(FaceId::new(if index & 1 == 0 { 7 } else { 9 })),
            "actual source properties must determine the face at {index}"
        );
        let DisplayItemKind::TextRun(run) = item.kind else {
            panic!("ordinary x must be consumed as text");
        };
        assert_eq!(run.text.as_ref(), "x");
    }
    assert!(next().is_none(), "the consumer must reach end of source");
}

fn r2_check_display_consumer_intervals(interval_count: usize, cursor: bool) {
    use neovm_value::value::text_props::text_property_table_clones_for_test;
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = r2_alternating_display_string(interval_count);
    let mut resolver = SymbolFaceResolver;
    let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
    let before_intervals = r2_display_interval_count();
    let before_tables = text_property_table_clones_for_test();
    if cursor {
        let mut source = LispStringSourceCursor::new(
            71,
            value,
            RenderFaceRef::Inherit,
            LispStringSourceOrigin::Normal,
            StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
        )
        .expect("actual Lisp string source cursor");
        r2_consume_alternating_display_items(|| source.next_item(&mut context), interval_count);
    } else {
        let mut source = LispStringSourceFrame::new(
            71,
            value,
            RenderFaceRef::Inherit,
            LispStringSourceOrigin::Normal,
            StringSourceRootScope::Rooted(_eval.owned_root_retainer()),
        )
        .expect("actual Lisp string source frame");
        r2_consume_alternating_display_items(
            || match source.next_action(
                &mut context,
                TtyGlyphlessCharDisplay::default(),
                &LispStringInvisibility::default(),
            ) {
                LispStringAction::Emit(item) => Some(item),
                LispStringAction::PopFrame => None,
                _ => panic!("face-only source must emit text or finish"),
            },
            interval_count,
        );
    }
    let intervals = r2_display_interval_count() - before_intervals;
    let tables = text_property_table_clones_for_test() - before_tables;
    assert_eq!(
        (intervals, tables),
        (0, 0),
        "constructing and consuming {interval_count} property intervals (cursor={cursor}) copied the source"
    );
}

macro_rules! r2_display_consumer_case {
    ($name:ident, $count:expr, $cursor:expr) => {
        #[test]
        fn $name() {
            r2_check_display_consumer_intervals($count, $cursor);
        }
    };
}

r2_display_consumer_case!(
    r2_lisp_frame_consumption_no_interval_copies_2k,
    2_048,
    false
);
r2_display_consumer_case!(
    r2_lisp_frame_consumption_no_interval_copies_16k,
    16_384,
    false
);
r2_display_consumer_case!(
    r2_lisp_frame_consumption_no_interval_copies_64k,
    65_536,
    false
);
r2_display_consumer_case!(
    r2_lisp_cursor_consumption_no_interval_copies_2k,
    2_048,
    true
);
r2_display_consumer_case!(
    r2_lisp_cursor_consumption_no_interval_copies_16k,
    16_384,
    true
);
r2_display_consumer_case!(
    r2_lisp_cursor_consumption_no_interval_copies_64k,
    65_536,
    true
);

// Deliberately separate from the consumer regressions: prove both counters
// observe the current deep-copy operation rather than reporting constant zero.
#[test]
fn r2_owned_string_table_copy_counter_positive_control() {
    use neovm_value::value::text_props::text_property_table_clones_for_test;
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let value = r2_alternating_display_string(2_048);
    let before_intervals = r2_display_interval_count();
    let before_tables = text_property_table_clones_for_test();
    let owned = neovm_core::emacs_core::value::get_string_text_properties_table_for_value(value)
        .expect("explicit owned-copy positive control");
    assert_eq!(owned.interval_plist_runs_for_test().len(), 2_048);
    assert!(r2_display_interval_count() - before_intervals >= 2_048);
    assert_eq!(text_property_table_clones_for_test() - before_tables, 1);
}

/// Safety regression for the actual frame owner, independent of ACTIVE source
/// dependency capture. The resolver deliberately models a collecting callback;
/// this does not claim that a production GNU face callback bug was reproduced.
#[test]
fn rooted_lisp_string_frame_keeps_detached_face_operands_through_callback_gc() {
    use neovm_core::emacs_core::value::set_string_text_properties_for_value;

    fn live_count() -> usize {
        unsafe { neovm_core::tagged::gc::with_tagged_heap(|heap| heap.allocated_count()) }
    }

    struct CollectingFaceResolver<'a> {
        evaluator: &'a mut Context,
        calibrated_live: usize,
        original_face_bits: [usize; 2],
        collected: bool,
        calls: usize,
    }

    impl DisplayItemFaceResolver for CollectingFaceResolver<'_> {
        fn resolve_face_ref(&mut self, _base: RenderFaceRef, face_value: Value) -> RenderFaceRef {
            if !self.collected {
                self.evaluator.gc_collect_exact();
                // Fail before dereferencing any old managed operand, or
                // returning to the frame, if its explicit leases are broken.
                assert_eq!(
                    live_count(),
                    self.calibrated_live,
                    "the frame must retain the independently calibrated source and old plist graphs"
                );
                self.collected = true;
            }
            self.calls += 1;
            let index = self
                .original_face_bits
                .iter()
                .position(|bits| *bits == face_value.bits())
                .expect("resolve the original captured face, not the replacement source state");
            let payload = face_value
                .as_vector_data()
                .expect("original managed face vector");
            assert_eq!(payload.len(), 1);
            assert_eq!(
                payload.at(0).as_utf8_str(),
                Some(["captured left face", "captured right face"][index]),
                "the detached original operand must remain readable after callback GC"
            );
            RenderFaceRef::FaceId(FaceId::new([71, 72][index]))
        }

        fn resolve_face_sources(
            &mut self,
            mut base: RenderFaceRef,
            sources: &OrderedFaceSources,
        ) -> RenderFaceRef {
            for value in sources.values() {
                base = self.resolve_face_ref(base, value);
            }
            base
        }

        fn face_has_box(&self, _face: RenderFaceRef) -> bool {
            false
        }
    }

    let mut evaluator = neovm_core::emacs_core::eval_hook_installers::new_context();
    let face = Value::symbol("face");
    evaluator.gc_collect_exact();
    let baseline = live_count();
    let left = Value::vector(vec![Value::string("captured left face")]);
    let right = Value::vector(vec![Value::string("captured right face")]);
    let source = Value::string_with_text_properties(
        "ab",
        vec![
            StringTextPropertyRun {
                start: 0,
                end: 1,
                plist: Value::list(vec![face, left]),
            },
            StringTextPropertyRun {
                start: 1,
                end: 2,
                plist: Value::list(vec![face, right]),
            },
        ],
    );
    let mut frame = LispStringSourceFrame::new(
        91,
        source,
        RenderFaceRef::Inherit,
        LispStringSourceOrigin::Normal,
        StringSourceRootScope::Rooted(evaluator.owned_root_retainer()),
    )
    .expect("actual rooted string frame");
    let safety_guard = (
        evaluator.retain_gc_roots([source]),
        evaluator
            .owned_root_retainer()
            .retain_text_property_read_view(Some(
                frame.props.as_ref().expect("captured frame properties"),
            ))
            .unwrap(),
    );
    // The source no longer owns either old face plist. Only the independent
    // safety guard and the actual frame's snapshot leases can retain them.
    set_string_text_properties_for_value(source, Vec::new());
    evaluator.gc_collect_exact();
    let calibrated_live = live_count();
    assert!(
        calibrated_live > baseline,
        "the fixture must contain managed operands"
    );
    drop(safety_guard);

    {
        let mut resolver = CollectingFaceResolver {
            evaluator: &mut evaluator,
            calibrated_live,
            original_face_bits: [left.bits(), right.bits()],
            collected: false,
            calls: 0,
        };
        // No automatic compositions, display replacements, or managed
        // allocations precede the first callback in this face-only fixture.
        let mut context = DisplaySourceContext::with_face_resolver(&mut resolver);
        for (index, text) in ["a", "b"].into_iter().enumerate() {
            let LispStringAction::Emit(item) = frame.next_action(
                &mut context,
                TtyGlyphlessCharDisplay::default(),
                &LispStringInvisibility::default(),
            ) else {
                panic!("the captured character must produce a real frame item");
            };
            assert_eq!(
                item.face,
                RenderFaceRef::FaceId(FaceId::new([71, 72][index]))
            );
            assert_eq!(
                item.span.start,
                DisplaySourcePosition::lisp_string(91, index, index)
            );
            assert_eq!(
                item.span.end,
                DisplaySourcePosition::lisp_string(91, index + 1, index + 1)
            );
            let DisplayItemKind::TextRun(run) = item.kind else {
                panic!("ordinary captured character must remain text");
            };
            assert_eq!(run.text.as_ref(), text);
        }
        assert!(matches!(
            frame.next_action(
                &mut context,
                TtyGlyphlessCharDisplay::default(),
                &LispStringInvisibility::default(),
            ),
            LispStringAction::PopFrame
        ));
        drop(context);
        assert!(
            resolver.collected,
            "the real frame must reach the collecting callback"
        );
        assert!(resolver.calls >= 2, "both captured faces must be resolved");
    }

    drop(frame);
    evaluator.gc_collect_exact();
    assert_eq!(
        live_count(),
        baseline,
        "frame release must reclaim the detached graph"
    );
    // Only counts are queried after release; never inspect the reclaimed
    // source, old plist heads, face vectors, or payload strings.
}

#[test]
fn explicit_composition_crosses_inner_fontification_boundaries() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let id = eval.buffer_manager().current_buffer().unwrap().id();
    {
        let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
        buffer.insert("\\mathbb{E} tail");
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(10)),
            Value::symbol("composition"),
            Value::list(vec![
                Value::fixnum(0),
                Value::fixnum(10),
                Value::vector(vec![Value::fixnum('𝔼' as i64)]),
            ]),
        );
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(7), EmacsBytePos::new(8)),
            Value::symbol("face"),
            Value::symbol("bold"),
        );
    }
    let collect_from = |eval: &neovm_core::emacs_core::eval::Context, start| {
        let buffer = eval.buffer_manager().get(id).unwrap();
        let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
        let mut source = BufferTextSourceCursor::new(
            id,
            &snapshot,
            start,
            buffer.total_char_end_pos(),
            RenderFaceRef::FaceId(FaceId::new(3)),
        );
        collect_items(&mut source)
    };
    let items = collect_from(&eval, CharPos0::ZERO);
    assert_eq!(item_texts(&items), ["𝔼", " tail"]);
    assert_eq!(
        items[0].span.end,
        DisplaySourcePosition::buffer(id, CharPos0::new(10), EmacsBytePos::new(10))
    );
    assert_eq!(
        item_texts(&collect_from(&eval, CharPos0::new(1))).concat(),
        "mathbb{E} tail",
    );

    // A property that stops before the declared composition length is not
    // permission to substitute or consume the rest of the source.
    eval.buffer_manager_mut()
        .get_mut(id)
        .unwrap()
        .text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(9), EmacsBytePos::new(10)),
            Value::symbol("composition"),
            Value::NIL,
        );
    assert_eq!(
        item_texts(&collect_from(&eval, CharPos0::ZERO)).concat(),
        "\\mathbb{E} tail",
    );
}

#[test]
fn explicit_composition_validity_matches_gnu_unclipped_extent_and_point_gate() {
    use crate::neovm_bridge::{
        newline_at_charpos_breaks_row, point_breaks_static_composition, valid_static_composition_at,
    };

    let make_comp = |len: i64, ch: char| {
        Value::list(vec![
            Value::fixnum(0),
            Value::fixnum(len),
            Value::vector(vec![Value::fixnum(ch as i64)]),
        ])
    };

    // 1. Point strictly inside [start, end) suppresses composition (b3, src/xdisp.c:6868)
    //    and triggers `point_breaks_static_composition` (src/xdisp.c:17235-17263).
    {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        {
            let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
            buffer.insert("ab\\mathbb{E} tail");
            buffer.text_props_put_property_in_emacs_byte_range(
                EmacsByteRange::new(EmacsBytePos::new(2), EmacsBytePos::new(12)),
                Value::symbol("composition"),
                make_comp(10, '@'),
            );
        }
        let buffer = eval.buffer_manager().get(id).unwrap();
        assert!(
            valid_static_composition_at(buffer, CharPos0::new(2), Some(CharPos0::new(2)), true)
                .is_some()
        );
        assert!(
            valid_static_composition_at(buffer, CharPos0::new(2), Some(CharPos0::new(6)), true)
                .is_none()
        );
        assert!(
            valid_static_composition_at(buffer, CharPos0::new(2), Some(CharPos0::new(12)), true)
                .is_some()
        );
        assert!(point_breaks_static_composition(
            buffer,
            CharPos0::new(2),
            CharPos0::new(6)
        ));
        assert!(point_breaks_static_composition(
            buffer,
            CharPos0::new(6),
            CharPos0::new(12)
        ));
        assert!(!point_breaks_static_composition(
            buffer,
            CharPos0::new(0),
            CharPos0::new(2)
        ));
    }

    // 2. Unclipped extent across narrowing (src/intervals.c:2135-2168):
    //    - e3: [0, 10) narrowed to [0, 5) still composes because unclipped end - start == 10.
    //    - d3: [0, 11) narrowed to [0, 10) does NOT compose because unclipped end - start == 11 != 10.
    //    - e2: [0, 12) narrowed to [2, 16) does NOT compose because unclipped start 0 < pos 2.
    {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let prop = make_comp(10, '@');
        {
            let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
            buffer.insert("\\mathbb{E} tail");
            buffer.text_props_put_property_in_emacs_byte_range(
                EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(10)),
                Value::symbol("composition"),
                prop,
            );
            buffer.narrow_to_emacs_byte_range(EmacsByteRange::new(
                EmacsBytePos::new(0),
                EmacsBytePos::new(5),
            ));
        }
        let buffer = eval.buffer_manager().get(id).unwrap();
        let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
        let mut source = BufferTextSourceCursor::new(
            id,
            &snapshot,
            CharPos0::ZERO,
            buffer.point_max_char_pos(),
            RenderFaceRef::FaceId(FaceId::new(3)),
        );
        assert_eq!(item_texts(&collect_items(&mut source)), ["@"], "e3");

        // d3: extend eq property to 11 bytes, narrow to [0, 10).
        {
            let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
            buffer.widen();
            buffer.text_props_put_property_in_emacs_byte_range(
                EmacsByteRange::new(EmacsBytePos::new(10), EmacsBytePos::new(11)),
                Value::symbol("composition"),
                prop,
            );
            buffer.narrow_to_emacs_byte_range(EmacsByteRange::new(
                EmacsBytePos::new(0),
                EmacsBytePos::new(10),
            ));
        }
        let buffer = eval.buffer_manager().get(id).unwrap();
        let snapshot = LayoutBufferSnapshot::from_buffer(buffer);
        let mut source = BufferTextSourceCursor::new(
            id,
            &snapshot,
            CharPos0::ZERO,
            buffer.point_max_char_pos(),
            RenderFaceRef::FaceId(FaceId::new(3)),
        );
        assert_eq!(
            item_texts(&collect_items(&mut source)).concat(),
            "\\mathbb{E}",
            "d3"
        );
    }

    // 3. Invalid truncated newline-spanning composition must NOT suppress row breaks (g3).
    {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        {
            let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
            buffer.insert("a\nbcd\n");
            // Valid 3-char composition over "a\nb" [0, 3): newline at 1 does NOT break row.
            buffer.text_props_put_property_in_emacs_byte_range(
                EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(3)),
                Value::symbol("composition"),
                make_comp(3, '@'),
            );
        }
        let buffer = eval.buffer_manager().get(id).unwrap();
        assert!(!newline_at_charpos_breaks_row(
            buffer,
            CharPos0::new(1),
            None
        ));

        // Truncate [2, 3) -> remaining run [0, 2) has length 2 != 3 -> INVALID: newline at 1 breaks row!
        eval.buffer_manager_mut()
            .get_mut(id)
            .unwrap()
            .text_props_put_property_in_emacs_byte_range(
                EmacsByteRange::new(EmacsBytePos::new(2), EmacsBytePos::new(3)),
                Value::symbol("composition"),
                Value::NIL,
            );
        let buffer = eval.buffer_manager().get(id).unwrap();
        assert!(newline_at_charpos_breaks_row(
            buffer,
            CharPos0::new(1),
            None
        ));
    }
}
