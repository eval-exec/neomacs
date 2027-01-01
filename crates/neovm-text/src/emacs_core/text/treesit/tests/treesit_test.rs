use super::*;

#[test]
fn buffer_edit_without_tree_does_not_track_pending_edit() {
    crate::test_utils::init_test_tracing();
    let mut manager = TreeSitterManager::new();
    let buffer_id = BufferId(7);
    let mut buffer = Buffer::new(
        buffer_id,
        Value::string("test"),
        neovm_edit::buffer::shared::SavedPointBeforeCommand::new_editor_global(),
    );
    buffer.insert("alpha\nbeta\ngamma\n");
    let end = buffer.accessible_emacs_byte_range().end();

    manager.begin_buffer_edit(buffer_id, &buffer, EmacsByteRange::new(end, end));

    assert!(manager.pending_edits.is_empty());
}

/// GNU clips a recorded change into the **parser's** `visible_beg`/`visible_end`
/// (`src/treesit.c:1420-1435`), not into whatever restriction the buffer
/// happens to carry while the edit runs.
#[test]
fn parser_edit_positions_are_relative_to_the_parser_window() {
    crate::test_utils::init_test_tracing();
    let buffer_id = BufferId(7);
    let mut buffer = Buffer::new(
        buffer_id,
        Value::string("test"),
        neovm_edit::buffer::shared::SavedPointBeforeCommand::new_editor_global(),
    );
    buffer.insert("hidden\nalpha\nbeta\nhidden");
    // The buffer is wide open; only this parser's tree is restricted.
    let window = EmacsByteRange::from_usize(7, 17);

    let p1 = TreesitParserId::new(1).expect("non-zero");
    let edit = PendingBufferEdit::for_buffer(
        &buffer,
        EmacsByteRange::from_usize(13, 17),
        ParserPointTracking::LineAndColumn,
        [(p1, window)].into_iter(),
    );
    let relative = edit.for_window(&buffer, p1, window, EmacsBytePos::new(17));

    assert_eq!(relative.edit.start_byte, 6);
    assert_eq!(relative.edit.old_end_byte, 10);
    assert_eq!(relative.edit.start_position, Point::new(1, 0));
    assert_eq!(relative.edit.old_end_position, Point::new(1, 4));
    assert_eq!(relative.new_visible, window);
}

#[test]
fn byte_only_parser_edit_preparation_does_not_scan_for_line_columns() {
    crate::test_utils::init_test_tracing();
    let buffer_id = BufferId(7);
    let mut buffer = Buffer::new(
        buffer_id,
        Value::string("test"),
        neovm_edit::buffer::shared::SavedPointBeforeCommand::new_editor_global(),
    );
    buffer.insert("alpha\nbeta\ngamma\n");
    let window = EmacsByteRange::from_usize(0, 17);

    let p1 = TreesitParserId::new(1).expect("non-zero");
    let edit = PendingBufferEdit::for_buffer(
        &buffer,
        EmacsByteRange::from_usize(11, 11),
        ParserPointTracking::BytesOnly,
        [(p1, window)].into_iter(),
    );

    assert!(
        edit.points.is_empty(),
        "a byte-only edit must not scan the buffer for line and column"
    );
    let relative = edit.for_window(&buffer, p1, window, EmacsBytePos::new(11));
    assert_eq!(relative.edit.start_byte, 11);
    assert_eq!(relative.edit.start_position, Point::new(1, 0));
    assert_eq!(relative.edit.old_end_position, Point::new(1, 0));
}

/// Check the actual InputEdit supplied to Tree-sitter: changed byte ranges
/// alone cannot detect incorrect point coordinates. GNU treesit_record_change_1
/// (src/treesit.c:1462-1510) supplies parser-relative points only when tracking
/// line/column, and otherwise uses TREESIT_TS_POINT_1_0.
#[test]
fn parser_input_edit_points_count_bytes_across_multiline_insert_and_replace() {
    crate::test_utils::init_test_tracing();
    for tracking in [
        ParserPointTracking::LineAndColumn,
        ParserPointTracking::BytesOnly,
    ] {
        // Replace beta, or insert immediately after it. Tabs count as one
        // byte; Greek letters count as two, regardless of display width.
        for (start, old_end, new_end, start_column) in [(10, 12, 16, 1), (12, 12, 18, 3)] {
            let mut buffer = Buffer::new(
                BufferId(7),
                Value::string("test"),
                neovm_edit::buffer::shared::SavedPointBeforeCommand::new_editor_global(),
            );
            buffer.insert("def f():\n\tβ = 2\n");
            let p1 = TreesitParserId::new(1).expect("non-zero");
            let p2 = TreesitParserId::new(2).expect("non-zero");
            let windows = [
                (p1, EmacsByteRange::from_usize(0, 17)),
                (p2, EmacsByteRange::from_usize(9, 17)),
            ];
            let edit = PendingBufferEdit::for_buffer(
                &buffer,
                EmacsByteRange::from_usize(start, old_end),
                tracking,
                windows.into_iter(),
            );

            buffer.delete_emacs_byte_range(EmacsByteRange::from_usize(start, old_end));
            buffer.goto_emacs_byte_pos(EmacsBytePos::new(start));
            buffer.insert("α\n\tδ");

            for (parser_id, window) in windows {
                let relative =
                    edit.for_window(&buffer, parser_id, window, EmacsBytePos::new(new_end));
                let base = window.start().get();
                assert_eq!(
                    (
                        relative.edit.start_byte,
                        relative.edit.old_end_byte,
                        relative.edit.new_end_byte
                    ),
                    (start - base, old_end - base, new_end - base),
                    "{tracking:?}, start={start}, parser={parser_id}",
                );
                let expected_points = match tracking {
                    ParserPointTracking::LineAndColumn => {
                        let first_row = usize::from(parser_id == p1);
                        (
                            Point::new(first_row, start_column),
                            Point::new(first_row, 3),
                            Point::new(first_row + 1, 3),
                        )
                    }
                    ParserPointTracking::BytesOnly => {
                        (Point::new(1, 0), Point::new(1, 0), Point::new(1, 0))
                    }
                };
                assert_eq!(
                    (
                        relative.edit.start_position,
                        relative.edit.old_end_position,
                        relative.edit.new_end_position
                    ),
                    expected_points,
                    "{tracking:?}, start={start}, parser={parser_id}",
                );
                assert_eq!(
                    relative.new_visible,
                    EmacsByteRange::from_usize(base, 17 + new_end - old_end),
                );
            }
        }
    }
}

#[test]
fn walk_edit_node_collection_filters_stale_reparse_epoch_and_tree_ptr() {
    crate::test_utils::init_test_tracing();
    let mut manager = TreeSitterManager::new();
    let live_tree_ptr = std::ptr::dangling::<ffi::TSTree>();
    let stale_tree_ptr = (live_tree_ptr as usize + 64) as *const ffi::TSTree;
    let raw_for = |tree: *const ffi::TSTree, id_addr: usize| ffi::TSNode {
        context: [0; 4],
        id: id_addr as *const std::ffi::c_void,
        tree,
    };

    let parser_id = manager.insert_parser(
        Value::NIL,
        BufferId(1),
        BufferId(1),
        neovm_value::intern::intern("json"),
        Value::NIL,
        Parser::new(),
        false,
    );
    let other_parser_id = manager.insert_parser(
        Value::NIL,
        BufferId(1),
        BufferId(1),
        neovm_value::intern::intern("json"),
        Value::NIL,
        Parser::new(),
        false,
    );

    let n10 = TreesitNodeId::new(10).expect("non-zero");
    let n11 = TreesitNodeId::new(11).expect("non-zero");
    let n12 = TreesitNodeId::new(12).expect("non-zero");
    let n13 = TreesitNodeId::new(13).expect("non-zero");

    manager.nodes.insert(
        n10,
        NodeEntry {
            parser_id,
            raw: raw_for(live_tree_ptr, 0x100),
            reparse_epoch: 2,
        },
    );
    manager.nodes.insert(
        n11,
        NodeEntry {
            parser_id,
            raw: raw_for(live_tree_ptr, 0x200),
            reparse_epoch: 1, // stale reparse_epoch
        },
    );
    manager.nodes.insert(
        n12,
        NodeEntry {
            parser_id,
            raw: raw_for(stale_tree_ptr, 0x300),
            reparse_epoch: 2, // stale tree pointer
        },
    );
    manager.nodes.insert(
        n13,
        NodeEntry {
            parser_id: other_parser_id, // unrelated parser
            raw: raw_for(stale_tree_ptr, 0x400),
            reparse_epoch: 1,
        },
    );
    manager
        .parsers
        .get_mut(&parser_id)
        .expect("parser 1")
        .node_ids
        .extend([n10, n11, n12]);
    manager
        .parsers
        .get_mut(&other_parser_id)
        .expect("parser 2")
        .node_ids
        .insert(n13);

    let (live_nodes, mut stale_removals) =
        manager.collect_nodes_for_walk_edit(parser_id, 2, live_tree_ptr as usize);
    stale_removals.sort_by_key(|(id, _)| *id);

    assert_eq!(live_nodes.len(), 1);
    assert_eq!(live_nodes[0].0, n10);
    assert_eq!(live_nodes[0].1.id, 0x100 as *const std::ffi::c_void);
    assert_eq!(stale_removals.len(), 2);
    assert_eq!(stale_removals[0].0, n11);
    assert!(stale_removals[0].1.is_none());
    assert_eq!(stale_removals[1].0, n12);
    assert!(stale_removals[1].1.is_none());
}
