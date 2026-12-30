//! Round 3w (plan-3w.md section 3): Context is `repr(C)` in the field order
//! rustc chose for main at e5fd507ac9, so moving GNU-global state into the
//! World moves no field. This pins every offset; a failure means a field
//! changed size or was added out of place, which shifts the hot set and the
//! JIT's Context ABI. The later native-stack probe and bytecode-position
//! fields are explicitly included below; test instrumentation is accounted
//! for separately from the production layout.

#![cfg(all(target_arch = "x86_64", target_os = "linux"))]

use super::Context;
use crate::emacs_core::eval::data::minibuffer::MinibufferManager;
use crate::emacs_core::eval::data::process_state::{
    BackendWaitEntry, NativeConnectObservationSlot, ProcessManager, ProcessWaitBackend,
};
use crate::emacs_core::eval::interactive_registry::InteractiveRegistry;
use crate::emacs_core::eval::native_stack::NativeStackProbe;
use neovm_text::emacs_core::regex::MatchData;
use std::mem::{offset_of, size_of};

/// Offset of a private `EditRuntime` field inside `Context`.
/// The field offset is read in neovm-edit; `edit` itself stays public.
fn edit_field(offset_in_edit: usize) -> usize {
    offset_of!(Context, edit) + offset_in_edit
}

#[test]
fn every_context_offset_is_mains() {
    // The release layout is the measured, shipped one. MatchData carries the
    // only debug/release difference: `read_mask` (`#[cfg(debug_assertions)]
    // read_mask: Cell<u64>`, text/regex/mod.rs:807, consumed by
    // `match_stats::count_first_some_read` at :1541/:1568). Context embeds
    // MatchData inline at `match_data` (offset 2800: 2824 after the 2815726c83
    // frame-input growth, less 16 for the CommandLoop::prefix_arg removal
    // recorded below, plus 8 for the GcRuntimeSettingsCache growth recorded
    // below, less 16 for the redisplay-signature epoch removal recorded
    // below); MatchData is 232 bytes in
    // debug and 224 in release, so every later field moves by that word in a
    // debug build. Pinning the size of MatchData makes a future layout change
    // fail here instead of being absorbed by the offset adjustment.
    #[cfg(debug_assertions)]
    assert_eq!(size_of::<MatchData>(), 232, "MatchData size (debug)");
    #[cfg(not(debug_assertions))]
    assert_eq!(size_of::<MatchData>(), 224, "MatchData size (release)");
    // These inline owners retain test-only state. Pin every owner and each
    // extra independently: subtracting a measured owner size would silently
    // accept future production or instrumentation growth. The release table
    // predates these test adjustments (1808505616) and records production
    // InteractiveRegistry=272, MinibufferManager=80, ProcessManager=200.
    const INTERACTIVE_EXTRA: usize = 24; // three where-is usize counters (reverse-index builds, remapping lookups, remap probes)
    // cfg(test) max_depth: usize. field_borrows_live: Cell<bool> sits in that
    // tail, so the cfg(test) manager stays 88 bytes and later Context offsets
    // do not move. The flag is also present in test-support builds so
    // neovm-core's tests can read it. Release builds have neither field.
    const MINIBUFFER_EXTRA: usize = 8;
    const WAIT_GATE_EXTRA: usize = 24;
    const OBSERVATION_EXTRA: usize = 40;
    type WaitGate = std::sync::Mutex<Option<Box<dyn FnOnce(BackendWaitEntry) + Send>>>;
    assert_eq!(size_of::<usize>(), 8);
    assert_eq!(size_of::<InteractiveRegistry>(), 272 + INTERACTIVE_EXTRA);
    assert_eq!(size_of::<MinibufferManager>(), 80 + MINIBUFFER_EXTRA);
    assert!(
        std::mem::offset_of!(MinibufferManager, field_borrows_live) < 80 + MINIBUFFER_EXTRA,
        "field_borrows_live must live inside the cfg(test) manager"
    );
    assert_eq!(size_of::<WaitGate>(), WAIT_GATE_EXTRA);
    assert_eq!(size_of::<NativeConnectObservationSlot>(), OBSERVATION_EXTRA);
    assert_eq!(
        size_of::<ProcessWaitBackend>(),
        24 + WAIT_GATE_EXTRA + OBSERVATION_EXTRA
    );
    assert_eq!(
        size_of::<ProcessManager>(),
        200 + WAIT_GATE_EXTRA + OBSERVATION_EXTRA
    );
    // f919779a16 added two usize probe words; 8659f75255 added one bytecode
    // accounting word (renamed to position in 69eb051e9e). These are real
    // production fields after jit_stack_limit, so all later pins move by 24.
    // The per-cycle collector bank moved off Context onto the heap. Removing
    // that Duration (16 bytes) pulls `retained_frame_pins` back to the offset
    // the Duration occupied and shrinks both Context totals by 16. No earlier
    // offset moves. This commit re-blesses that pin.
    //
    // Deleted-frame keyboard pins (`retained_frame_pins`, a `Vec<Value>`,
    // 24 bytes) stay at offset 44648. No earlier offset moves.
    //
    // Condition-snapshot admission is one niche-optimized pointer, and it is
    // the trailing field. Nothing follows it, so no existing offset moves.
    // Measured: both profiles grow by 8. Release 44664 -> 44672. Debug
    // 44672 -> 44680. The pointer does not sit in trailing pad.
    //
    // 4e9d670c53 changed GcRuntimeSettingsCache from 48 to 56 bytes
    // (`gc_cons_percentage` became Option<f64>). The cache is an inline
    // Context field at offset 2128, so every production offset after its
    // 56-byte extent moved +8 and both totals grew by 8: release
    // 44696 -> 44704, debug 44704 -> 44712. The table below is in production
    // coordinates and carries that one-word shift; the instrumentation
    // boundaries in `adjusted` moved with it.
    assert_eq!(size_of::<NativeStackProbe>(), 16);
    const TEST_EXTRA: usize =
        INTERACTIVE_EXTRA + MINIBUFFER_EXTRA + WAIT_GATE_EXTRA + OBSERVATION_EXTRA;
    // 2815726c83 widened FrameLayoutInputState::smallest_opened_font_height from
    // u32 to Option<u32> (+8 padded). FrameLayoutInputState sits inline inside
    // RedisplaySignature's WorldSlot at offset 2528 (2512 after the -16
    // below), so every field from match_data onward shifts +8 in both
    // profiles; the Context total grows by the same single word
    // (frame_and_buffer_state is Option<Value>, unchanged).
    //
    // PEER 5806 removed the never-read `CommandLoop::prefix_arg` (16 bytes)
    // from `Context::command_loop` (offset 464). CommandLoop is stored inline
    // by WorldSlot, so every field after command_loop, the four adjustment
    // boundaries below, and the Context total each moved -16 in both
    // profiles. This is a deliberate, gate-verified layout change: the JIT
    // reads Context offsets through `offset_of!` and hashes them for AOT
    // invalidation, so no hard-coded ABI number outlives the deletion.
    // The automatic-composition metrics seam appends
    // `font_glyph_metrics_fn: Option<FontGlyphMetricsFn>` (16 bytes in both
    // profiles) after the pinned layout: a trailing box leaves every field
    // offset above and every JIT-baked offset unchanged and only moves the
    // Context total.  The per-method driver boxes will be collapsed into one
    // FontDriver slot by N-font-driver-vtable.
    //
    // The idle signature no longer carries `obarray_function_epoch` or
    // `symbol_property_revision` (two `u64`s). GNU `Ffset` and `Fput` set no
    // redisplay flag, so those epochs are not visible state. The signature's
    // WorldSlot reserves `Option<RedisplaySignature>`, shrinks by 16, and
    // every field from `match_data` onward moves -16. Both totals shrink by
    // 16. No earlier offset moves.
    //
    // `realized_fontset_fn: Option<RealizedFontsetFn>` is the same kind of
    // trailing box (16 bytes in both profiles) appended after the pinned
    // layout, so every field offset above and every JIT-baked offset are
    // unchanged and only the Context total moves (debug 44712 -> 44728,
    // release 44704 -> 44720).
    //
    // `no_safe_handled_frame` is `Option<FrameId>` (16 bytes), appended after
    // `realized_fontset_fn`. No earlier offset moves. With both trailing
    // fields the totals are debug 44744 and release 44736.
    //
    // N-font-driver-vtable collapses the three per-method font driver boxes
    // (`font_shape_fn`, `font_glyph_metrics_fn`, `realized_fontset_fn`) into
    // one 16-byte `font_driver: Option<Box<dyn FontDriver>>` slot in place at
    // offset 10648 and removes `font_glyph_metrics_fn` and
    // `realized_fontset_fn` from the tail. Zero pinned or JIT offsets move;
    // both totals shrink by 32 bytes (debug 44744 -> 44712, release
    // 44736 -> 44704).
    // S3b.1 class 7 moved `visual_config` (`neomacs_display_protocol::VisualConfig`,
    // 4144 bytes) off `Context` (offset 4048) into accessor-owned World
    // `GlobalState::visual_config`: less 4144 for the visual_config -> GlobalState
    // move (S3b.1 class 7). Every pinned field from `vm_root_frames` onward, the
    // `processes` instrumentation boundary (`9136 -> 4992`), and both Context totals
    // shift by -4144 (debug 44712 -> 40568, release 44704 -> 40560). Every JIT
    // Context offset is computed via `offset_of!(Context, ...)`, so no hardcoded
    // ABI offset past 4048 exists. 4144 is VisualConfig's size at that
    // move; it is no longer part of Context, so its later growth or
    // shrinkage (window-animation effect settings) moves no Context offset
    // and is not pinned here.
    // The lift batch removed `input_rx` (`HostInputReceiver`, 16 bytes, offset
    // 3024): less 16 for input_rx -> World host_input (lift batch). Every owner
    // reads the World's one host input slot through an accessor, so an owner
    // built before the host attached (a daemon's startup worker) is not left
    // with a stale per-owner copy. Every pinned field from `eval_task_rx`
    // onward, the instrumentation boundaries (`3280 -> 3264`, `3552 -> 3536`,
    // `4992 -> 4976`), and both totals shift by -16 (debug 40568 -> 40552,
    // release 40560 -> 40544).
    assert_eq!(
        size_of::<crate::emacs_core::eval::host_input::HostInputReceiver>(),
        16,
        "HostInputReceiver size removed from Context"
    );
    // ITU-2 appends `itu: Box<itu::ItuState>` (8 bytes) as the trailing field
    // after `no_safe_handled_frame`, and retires superseded `tier_i: TierI`
    // (184 bytes at offset 4720): every pinned field from
    // `last_uncaught_signal_backtrace` onward and the `processes` boundary
    // (`4976 -> 4792`) shift by -184, and totals move 40560 -> 40376 (debug)
    // and 40552 -> 40368 (release).
    // Slice 3.1 `nmjit` appends `cached_nmjit_era: Option<Box<NmjitMainEraCache>>`
    // (+8 bytes under `#[cfg(feature = "jit")]`) after `itu` so Main's open-era
    // fast probe avoids per-call `RefCell::borrow` and `Arc::clone` without
    // shifting any pinned offset.
    // `#18859` appends `display_var_fingerprint_memo: Box<DisplayVarFingerprintMemo>`
    // (+8 B, `Send + Sync`) and `display_var_fingerprint_memo_active: AtomicBool`
    // (+8 B padded, `Send + Sync`) at the tail so every pinned offset above
    // stays unchanged (`Option<RedisplaySignature>` keeps its exact 288-byte
    // footprint via boxed `other_visible_frames` + packed `active_minibuffer_window`).
    const DISPLAY_VAR_MEMO_EXTRA: usize = 16;
    #[cfg(feature = "jit")]
    const NMJIT_ERA_CACHE_EXTRA: usize = 8;
    #[cfg(not(feature = "jit"))]
    const NMJIT_ERA_CACHE_EXTRA: usize = 0;
    // #18052 r7 R1 appends `quit_suspensions: Option<Box<QuitSuspensionStack>>`
    // (+8 bytes, niche-optimized) after `cached_nmjit_era` without shifting any
    // pinned offset.
    const QUIT_SUSPENSIONS_EXTRA: usize = 8;
    // r7 B9 moves `require_stack` and `loads_in_progress` (two 24-byte Vecs)
    // into World `GlobalState`, leaving two 8-byte `WorldSlot`s: -32 bytes,
    // and every pinned offset after `require_stack` moves down by 32.
    // Deleting the dead `hash_table_test_registry` (`HeapRegistryHandle`, 16
    // bytes at offset 6096) after making symbol `hash-table-test` plists the
    // sole source of truth pulls every field from `file_notify_registry`
    // onward back by 16 and shrinks both totals by 16 (debug 40376 -> 40360,
    // release 40368 -> 40352).
    // G6 appends `reclaim_participant: Box<ReclaimParticipant>` (+8 bytes) at
    // the tail of Context without shifting any pinned offset.
    const RECLAIM_PARTICIPANT_EXTRA: usize = 8;
    // Per-owner nested key-reader scope stack appended after the pinned layout
    // (`Vec<KeyReaderFrame>` plus the scope-token counter = 32 bytes): only the
    // Context total grows.
    const KEY_READER_SCOPES_EXTRA: usize = 32;
    // Late graphical-connection establisher slot appended after the pinned
    // layout (`GraphicalConnectionEstablisherSlot` = 24 bytes): only the
    // Context total grows.
    const GRAPHICAL_ESTABLISHER_EXTRA: usize = 24;
    // `signaling_function: Value` is appended after the pinned layout.
    const SIGNALING_FUNCTION_EXTRA: usize = 8;
    assert_eq!(
        size_of::<super::protocol::GraphicalConnectionEstablisherSlot>(),
        GRAPHICAL_ESTABLISHER_EXTRA,
        "GraphicalConnectionEstablisherSlot size"
    );
    // `command_loop` (offset 464, stored inline):
    // - GNU `single_kboard` / `kboard_stack` + #840 `IdleClock` moved
    //   `CommandLoop` from 1136 -> 1176 (+40).
    // - Boxing `KeyEchoState::Immediate(Box<ImmediateKeyEcho>)` shrinks
    //   `KeyEchoState` from 48B (88B after #1589 added `text: LispString`)
    //   to 8B (-40 from 1176, -80 from 1216), restoring `CommandLoop` to
    //   1136 bytes.
    // - Boxing `ReadKeySequenceState` buffers (`Option<Box<..>>`, 8B vs 48B
    //   prior / 72B after #1639 added `expanded_mouse_events`) shrinks
    //   `CommandLoop` from 1136 -> 1096 (-40).
    // - #1648 splits `CommandKeys` (32B on `KBoard`, down from 48B) and global
    //   `RawKeyBuffer` (24B on `CommandLoop`), growing `CommandLoop` from
    //   1096 -> 1104 (+8; net -32 from 1136). JIT Context offsets come from
    //   `offset_of!`, so no baked offset moves with them.
    // - Boxing the mouse buttons of a `KBoard` (`Box<MouseButtons>`) shrinks
    //   `CommandLoop` from 1104 -> 872 (-232).
    const COMMAND_LOOP_REDUCTION: usize = 264;
    assert_eq!(
        size_of::<crate::emacs_core::eval::data::command_loop::KeyEchoState>(),
        8,
        "KeyEchoState size (niche-optimized Box)"
    );
    assert_eq!(
        size_of::<crate::emacs_core::eval::data::command_loop::ReadKeySequenceState>(),
        8,
        "ReadKeySequenceState size (niche-optimized Option<Box>)"
    );
    assert_eq!(
        size_of::<crate::emacs_core::eval::data::command_loop::CommandLoop>(),
        1136 - COMMAND_LOOP_REDUCTION,
        "CommandLoop size"
    );
    // #1211 replaces `automatic_retired_processes: Option<Vec<ProcessId>>`
    // (24 bytes) with `automatic_ephemerons: Option<Box<..>>` (8 bytes).
    const AUTOMATIC_EPHEMERONS_REDUCTION: usize = 24 - 8;
    // #1297 replaces `named_call_cache: FxHashMap<SymId, NamedCallCacheEntry>`
    // (32 bytes) with `NamedCallCache` (direct-mapped `Box<[NamedCallSlot; 4096]>`,
    // 8 bytes), matching `SymbolByteCodeCallCache`.
    const NAMED_CALL_CACHE_REDUCTION: usize = 32 - 8;
    assert_eq!(
        size_of::<super::NamedCallCache>(),
        32 - NAMED_CALL_CACHE_REDUCTION,
        "named-call cache size"
    );
    // Each of the 512 source-head slots shrinks from 64 bytes to 40.
    // VM profiling retains the native subroutine's symbol in its payload.
    const FORM_HEAD_CACHE_REDUCTION: usize = if cfg!(feature = "vm-profile") {
        512 * (64 - 48)
    } else {
        512 * (64 - 40)
    };
    assert_eq!(
        size_of::<super::FormHeadCache>(),
        512 * 64 - FORM_HEAD_CACHE_REDUCTION,
        "source-head cache size"
    );
    #[cfg(debug_assertions)]
    assert_eq!(
        size_of::<Context>(),
        40328
            - COMMAND_LOOP_REDUCTION
            - AUTOMATIC_EPHEMERONS_REDUCTION
            - NAMED_CALL_CACHE_REDUCTION
            + TEST_EXTRA
            + NMJIT_ERA_CACHE_EXTRA
            + DISPLAY_VAR_MEMO_EXTRA
            + QUIT_SUSPENSIONS_EXTRA
            + RECLAIM_PARTICIPANT_EXTRA
            + KEY_READER_SCOPES_EXTRA
            + GRAPHICAL_ESTABLISHER_EXTRA
            + SIGNALING_FUNCTION_EXTRA
            - FORM_HEAD_CACHE_REDUCTION,
        "Context size (debug with test instrumentation)"
    );
    #[cfg(not(debug_assertions))]
    assert_eq!(
        size_of::<Context>(),
        40320
            - COMMAND_LOOP_REDUCTION
            - AUTOMATIC_EPHEMERONS_REDUCTION
            - NAMED_CALL_CACHE_REDUCTION
            + TEST_EXTRA
            + NMJIT_ERA_CACHE_EXTRA
            + DISPLAY_VAR_MEMO_EXTRA
            + QUIT_SUSPENSIONS_EXTRA
            + RECLAIM_PARTICIPANT_EXTRA
            + KEY_READER_SCOPES_EXTRA
            + GRAPHICAL_ESTABLISHER_EXTRA
            + SIGNALING_FUNCTION_EXTRA
            - FORM_HEAD_CACHE_REDUCTION,
        "Context size (release with test instrumentation)"
    );
    let table: &[(usize, usize, &str)] = &[
        (
            2304,
            edit_field(neovm_edit::test_support::offset_of_combine_after_change_buffer()),
            "combine_after_change_buffer",
        ),
        (
            0,
            offset_of!(Context, selected_global_map),
            "selected_global_map",
        ),
        (16, offset_of!(Context, current_message), "current_message"),
        (
            64,
            offset_of!(Context, echo_area_buffers),
            "echo_area_buffers",
        ),
        (
            96,
            offset_of!(Context, minibuffer_selected_window),
            "minibuffer_selected_window",
        ),
        (
            112,
            offset_of!(Context, active_minibuffer_window),
            "active_minibuffer_window",
        ),
        (128, offset_of!(Context, threads), "threads"),
        (464, offset_of!(Context, command_loop), "command_loop"),
        (1600, offset_of!(Context, scroll_goal), "scroll_goal"),
        (
            1648,
            offset_of!(Context, materialized_face_table_source),
            "materialized_face_table_source",
        ),
        (
            1672,
            offset_of!(Context, gnu_redisplay_hooks),
            "gnu_redisplay_hooks",
        ),
        (
            2128,
            offset_of!(Context, gc_runtime_settings_cache),
            "gc_runtime_settings_cache",
        ),
        (
            2184,
            offset_of!(Context, interpreted_closure_filter_fn),
            "interpreted_closure_filter_fn",
        ),
        (
            2200,
            offset_of!(Context, in_flight_registry),
            "in_flight_registry",
        ),
        (
            2224,
            offset_of!(Context, cached_standard_case_table),
            "cached_standard_case_table",
        ),
        (2240, offset_of!(Context, edit.buffers), "buffers"),
        (2240, offset_of!(Context, edit), "edit"),
        (2240, offset_of!(Context, edit.buffers), "edit.buffers"),
        (
            2304,
            edit_field(neovm_edit::test_support::offset_of_combine_after_change_buffer()),
            "edit.combine_after_change_buffer",
        ),
        (
            2320,
            edit_field(neovm_edit::test_support::offset_of_combine_after_change_list()),
            "edit.combine_after_change_list",
        ),
        (
            2344,
            edit_field(neovm_edit::test_support::offset_of_last_overlay_modification_hooks()),
            "edit.last_overlay_modification_hooks",
        ),
        (
            2368,
            edit_field(neovm_edit::test_support::offset_of_interval_insert_behind_hooks()),
            "edit.interval_insert_behind_hooks",
        ),
        (
            2376,
            edit_field(neovm_edit::test_support::offset_of_interval_insert_in_front_hooks()),
            "edit.interval_insert_in_front_hooks",
        ),
        (
            2384,
            offset_of!(Context, window_layout_query_adapter),
            "window_layout_query_adapter",
        ),
        (
            2408,
            offset_of!(Context, pending_menu_bar_popup_anchor),
            "pending_menu_bar_popup_anchor",
        ),
        (
            2496,
            offset_of!(Context, code_conversion_workspace),
            "code_conversion_workspace",
        ),
        (
            2512,
            offset_of!(Context, last_redisplay_signature),
            "last_redisplay_signature",
        ),
        (2800, offset_of!(Context, match_data), "match_data"),
        (3024, offset_of!(Context, eval_task_rx), "eval_task_rx"),
        (3040, offset_of!(Context, specpdl), "specpdl"),
        (
            3064,
            offset_of!(Context, suspended_thread_bindings),
            "suspended_thread_bindings",
        ),
        (3088, offset_of!(Context, require_stack), "require_stack"),
        (
            3096,
            offset_of!(Context, loads_in_progress),
            "loads_in_progress",
        ),
        (
            3104,
            offset_of!(Context, load_read_cursors),
            "load_read_cursors",
        ),
        (
            2344,
            edit_field(neovm_edit::test_support::offset_of_last_overlay_modification_hooks()),
            "last_overlay_modification_hooks",
        ),
        (
            2320,
            edit_field(neovm_edit::test_support::offset_of_combine_after_change_list()),
            "combine_after_change_list",
        ),
        (3128, offset_of!(Context, bookmarks), "bookmarks"),
        (3208, offset_of!(Context, rectangle), "rectangle"),
        (3232, offset_of!(Context, interactive), "interactive"),
        (3504, offset_of!(Context, minibuffers), "minibuffers"),
        (3584, offset_of!(Context, modes), "modes"),
        (3928, offset_of!(Context, kmacro), "kmacro"),
        (4000, offset_of!(Context, vm_root_frames), "vm_root_frames"),
        (
            4024,
            offset_of!(Context, backtrace_args_stack),
            "backtrace_args_stack",
        ),
        (
            4048,
            offset_of!(Context, eval_temp_roots),
            "eval_temp_roots",
        ),
        (
            4072,
            offset_of!(Context, eval_call_roots),
            "eval_call_roots",
        ),
        (
            4096,
            offset_of!(Context, sequence_temp_root_frames),
            "sequence_temp_root_frames",
        ),
        (4120, offset_of!(Context, bc_buf), "bc_buf"),
        (4144, offset_of!(Context, jit_root_stack), "jit_root_stack"),
        (4168, offset_of!(Context, bc_frames), "bc_frames"),
        (
            4192,
            offset_of!(Context, condition_stack),
            "condition_stack",
        ),
        (
            4216,
            offset_of!(Context, pending_safe_funcalls),
            "pending_safe_funcalls",
        ),
        (
            4240,
            offset_of!(Context, interpreter_stacks),
            "interpreter_stacks",
        ),
        (4264, offset_of!(Context, jit_bind_stack), "jit_bind_stack"),
        (4288, offset_of!(Context, cconv_memo), "cconv_memo"),
        (
            4688,
            offset_of!(Context, last_uncaught_signal_backtrace),
            "last_uncaught_signal_backtrace",
        ),
        (4712, offset_of!(Context, daemon), "daemon"),
        (4760, offset_of!(Context, processes), "processes"),
        (4960, offset_of!(Context, abbrevs), "abbrevs"),
        (5016, offset_of!(Context, profiler), "profiler"),
        (
            5184,
            offset_of!(Context, shutdown_request),
            "shutdown_request",
        ),
        (
            5192,
            offset_of!(Context, window_edge_drag),
            "window_edge_drag",
        ),
        (
            5208,
            offset_of!(Context, integer_width_context),
            "integer_width_context",
        ),
        (5216, offset_of!(Context, owned_roots), "owned_roots"),
        (5232, offset_of!(Context, tagged_heap), "tagged_heap"),
        (5248, offset_of!(Context, obarray), "obarray"),
        (
            5288,
            offset_of!(Context, runtime_projection_mask),
            "runtime_projection_mask",
        ),
        (5304, offset_of!(Context, features), "features"),
        (5320, offset_of!(Context, xwidgets), "xwidgets"),
        (5448, offset_of!(Context, watchers), "watchers"),
        (
            5464,
            offset_of!(Context, active_variable_watchers),
            "active_variable_watchers",
        ),
        (5480, offset_of!(Context, registers), "registers"),
        (5528, offset_of!(Context, autoloads), "autoloads"),
        (5544, offset_of!(Context, treesit), "treesit"),
        (5560, offset_of!(Context, frames), "frames"),
        (5576, offset_of!(Context, quit_requested), "quit_requested"),
        (
            5584,
            offset_of!(Context, gstring_shape_cache),
            "gstring_shape_cache",
        ),
        (5632, offset_of!(Context, coding_systems), "coding_systems"),
        (5648, offset_of!(Context, face_table), "face_table"),
        (5672, offset_of!(Context, input_progress), "input_progress"),
        (
            5704,
            offset_of!(Context, body_redisplay_by_window),
            "body_redisplay_by_window",
        ),
        (
            5736,
            offset_of!(Context, body_redisplay_by_buffer),
            "body_redisplay_by_buffer",
        ),
        (5768, offset_of!(Context, chrome_dirty), "chrome_dirty"),
        (
            5872,
            offset_of!(Context, symbol_bytecode_call_cache),
            "symbol_bytecode_call_cache",
        ),
        (
            5880,
            offset_of!(Context, named_call_cache),
            "named_call_cache",
        ),
        (
            5912,
            offset_of!(Context, macro_perf_stats),
            "macro_perf_stats",
        ),
        (5928, offset_of!(Context, fringe_bitmaps), "fringe_bitmaps"),
        (6000, offset_of!(Context, ccl_registry), "ccl_registry"),
        (
            6016,
            offset_of!(Context, charset_registry),
            "charset_registry",
        ),
        (6032, offset_of!(Context, font_registry), "font_registry"),
        (
            6048,
            offset_of!(Context, terminal_registry),
            "terminal_registry",
        ),
        (
            6064,
            offset_of!(Context, file_notify_registry),
            "file_notify_registry",
        ),
        (
            6080,
            offset_of!(Context, window_configuration_registry),
            "window_configuration_registry",
        ),
        (
            6096,
            offset_of!(Context, dynamic_module_registry),
            "dynamic_module_registry",
        ),
        (6112, offset_of!(Context, pdump_image), "pdump_image"),
        (
            6120,
            offset_of!(Context, cached_system_name),
            "cached_system_name",
        ),
        (6128, offset_of!(Context, lexenv), "lexenv"),
        (6136, offset_of!(Context, quit_flag), "quit_flag"),
        (6144, offset_of!(Context, inhibit_quit), "inhibit_quit"),
        (6152, offset_of!(Context, throw_on_input), "throw_on_input"),
        (
            6160,
            offset_of!(Context, unwind_cleanup_depth),
            "unwind_cleanup_depth",
        ),
        (
            2368,
            edit_field(neovm_edit::test_support::offset_of_interval_insert_behind_hooks()),
            "interval_insert_behind_hooks",
        ),
        (
            2376,
            edit_field(neovm_edit::test_support::offset_of_interval_insert_in_front_hooks()),
            "interval_insert_in_front_hooks",
        ),
        (
            6168,
            offset_of!(Context, standard_syntax_table),
            "standard_syntax_table",
        ),
        (
            6176,
            offset_of!(Context, syntax_code_objects),
            "syntax_code_objects",
        ),
        (
            6184,
            offset_of!(Context, standard_category_table),
            "standard_category_table",
        ),
        (
            6192,
            offset_of!(Context, current_local_map),
            "current_local_map",
        ),
        (
            6200,
            offset_of!(Context, num_input_events),
            "num_input_events",
        ),
        (6208, offset_of!(Context, quit_char), "quit_char"),
        (6216, offset_of!(Context, redisplay_fn), "redisplay_fn"),
        (
            6232,
            offset_of!(Context, mode_line_display_flow),
            "mode_line_display_flow",
        ),
        (
            6240,
            offset_of!(Context, redisplay_prepare_fn),
            "redisplay_prepare_fn",
        ),
        (6256, offset_of!(Context, font_driver), "font_driver"),
        (
            6272,
            offset_of!(Context, scroll_preview_fn),
            "scroll_preview_fn",
        ),
        (
            6288,
            offset_of!(Context, display_idle_maintenance_fn),
            "display_idle_maintenance_fn",
        ),
        (
            6304,
            offset_of!(Context, frame_snapshot_fn),
            "frame_snapshot_fn",
        ),
        (6320, offset_of!(Context, display_host), "display_host"),
        (
            6336,
            offset_of!(Context, tty_frame_host_factory),
            "tty_frame_host_factory",
        ),
        (
            6352,
            offset_of!(Context, face_change_count),
            "face_change_count",
        ),
        (
            6360,
            offset_of!(Context, display_var_change_count),
            "display_var_change_count",
        ),
        (
            6368,
            offset_of!(Context, redisplay_generation),
            "redisplay_generation",
        ),
        (
            6376,
            offset_of!(Context, body_redisplay_all),
            "body_redisplay_all",
        ),
        (
            6384,
            offset_of!(Context, menu_bar_rebuild_generation),
            "menu_bar_rebuild_generation",
        ),
        (
            6392,
            offset_of!(Context, context_instance_id),
            "context_instance_id",
        ),
        (
            6400,
            offset_of!(Context, media_generation),
            "media_generation",
        ),
        (6408, offset_of!(Context, depth), "depth"),
        (6416, offset_of!(Context, eval_counter), "eval_counter"),
        (6424, offset_of!(Context, max_depth), "max_depth"),
        (6432, offset_of!(Context, gc_count), "gc_count"),
        (
            6440,
            offset_of!(Context, last_activation_thread),
            "last_activation_thread",
        ),
        (
            6448,
            offset_of!(Context, gc_inhibit_depth),
            "gc_inhibit_depth",
        ),
        (
            6456,
            offset_of!(Context, jit_root_stack_ptr),
            "jit_root_stack_ptr",
        ),
        (
            6464,
            offset_of!(Context, jit_root_stack_top),
            "jit_root_stack_top",
        ),
        (
            6472,
            offset_of!(Context, jit_root_stack_cap),
            "jit_root_stack_cap",
        ),
        (
            6480,
            offset_of!(Context, jit_stack_limit),
            "jit_stack_limit",
        ),
        (
            6488,
            offset_of!(Context, native_stack_probe),
            "native_stack_probe",
        ),
        (
            6504,
            offset_of!(Context, bytecode_stack_position),
            "bytecode_stack_position",
        ),
        (
            6512,
            offset_of!(Context, jit_stack_scratch),
            "jit_stack_scratch",
        ),
        (6568, offset_of!(Context, next_resume_id), "next_resume_id"),
        (6576, offset_of!(Context, owner), "owner"),
        (
            6584,
            offset_of!(Context, apply_fast_path_epoch),
            "apply_fast_path_epoch",
        ),
        (
            6592,
            offset_of!(Context, form_head_cache),
            "form_head_cache",
        ),
        (
            39360,
            offset_of!(Context, lexenv_assq_cache),
            "lexenv_assq_cache",
        ),
        (
            39872,
            offset_of!(Context, lexenv_special_cache),
            "lexenv_special_cache",
        ),
        (
            40128,
            offset_of!(Context, macro_expansion_scope_depth),
            "macro_expansion_scope_depth",
        ),
        (
            40136,
            offset_of!(Context, macro_expansion_mutation_epoch),
            "macro_expansion_mutation_epoch",
        ),
        (
            40144,
            offset_of!(Context, macro_expand_calls),
            "macro_expand_calls",
        ),
        (
            40152,
            offset_of!(Context, macro_expand_total_us),
            "macro_expand_total_us",
        ),
        (
            40160,
            offset_of!(Context, internal_interpreter_environment_symbol),
            "internal_interpreter_environment_symbol",
        ),
        (
            40164,
            offset_of!(Context, quit_flag_symbol),
            "quit_flag_symbol",
        ),
        (
            40168,
            offset_of!(Context, inhibit_quit_symbol),
            "inhibit_quit_symbol",
        ),
        (
            40172,
            offset_of!(Context, throw_on_input_symbol),
            "throw_on_input_symbol",
        ),
        (
            40176,
            offset_of!(Context, kill_emacs_symbol),
            "kill_emacs_symbol",
        ),
        (40180, offset_of!(Context, attention), "attention"),
        (
            40184,
            offset_of!(Context, noninteractive_symbol),
            "noninteractive_symbol",
        ),
        (
            40188,
            offset_of!(Context, symbols_with_pos_enabled_symbol),
            "symbols_with_pos_enabled_symbol",
        ),
        (
            40192,
            offset_of!(Context, print_symbols_bare_symbol),
            "print_symbols_bare_symbol",
        ),
        (
            40196,
            offset_of!(Context, load_read_stream_token),
            "load_read_stream_token",
        ),
        (
            40200,
            offset_of!(Context, _reserved_debugging_output_file),
            "_reserved_debugging_output_file",
        ),
        (
            40204,
            offset_of!(Context, compiler_function_overrides_symbol),
            "compiler_function_overrides_symbol",
        ),
        (
            40208,
            offset_of!(Context, after_pdump_load_hook_pending),
            "after_pdump_load_hook_pending",
        ),
        (40209, offset_of!(Context, noninteractive), "noninteractive"),
        (
            40210,
            offset_of!(Context, symbols_with_pos_enabled),
            "symbols_with_pos_enabled",
        ),
        (
            40211,
            offset_of!(Context, print_symbols_bare),
            "print_symbols_bare",
        ),
        (
            40212,
            offset_of!(Context, _reserved_message_log_need_newline),
            "_reserved_message_log_need_newline",
        ),
        (
            40213,
            offset_of!(Context, echo_area_resize_exact_pending),
            "echo_area_resize_exact_pending",
        ),
        (
            40214,
            offset_of!(Context, _reserved_message_buf_print),
            "_reserved_message_buf_print",
        ),
        (40215, offset_of!(Context, shutdown_phase), "shutdown_phase"),
        (
            40216,
            offset_of!(Context, _reserved_input_mode_interrupt),
            "_reserved_input_mode_interrupt",
        ),
        (
            40217,
            offset_of!(Context, waiting_for_user_input),
            "waiting_for_user_input",
        ),
        (40218, offset_of!(Context, gc_pending), "gc_pending"),
        (
            40219,
            offset_of!(Context, gc_driver_active),
            "gc_driver_active",
        ),
        (40220, offset_of!(Context, gc_stress), "gc_stress"),
        (
            40221,
            offset_of!(Context, compiler_function_overrides_active),
            "compiler_function_overrides_active",
        ),
        (
            40222,
            offset_of!(Context, macro_perf_enabled),
            "macro_perf_enabled",
        ),
        (40223, offset_of!(Context, custom), "custom"),
        (
            40224,
            offset_of!(Context, frame_and_buffer_state),
            "frame_and_buffer_state",
        ),
        (
            40223,
            offset_of!(Context, loadup_dump_mode),
            "loadup_dump_mode",
        ),
        (
            40240,
            offset_of!(Context, retained_frame_pins),
            "retained_frame_pins",
        ),
        (
            40264,
            offset_of!(Context, condition_snapshots),
            "condition_snapshots",
        ),
    ];
    // Adjust only for independently pinned test/debug storage. Boundaries
    // use the table's production coordinates, never actual shifted offsets.
    // WorldSlot reserves its T's full size, so inline owner instrumentation
    // shifts exactly the later fields, while every production pin stays fixed.
    let debug_extra = size_of::<MatchData>() - 224;
    let adjusted = |pinned: usize| {
        pinned
            - if pinned > 5880 {
                NAMED_CALL_CACHE_REDUCTION
            } else {
                0
            }
            - if pinned > 6592 {
                FORM_HEAD_CACHE_REDUCTION
            } else {
                0
            }
            // `command_loop` sits at 464; every later pin moves with it.
            // `automatic_ephemerons` follows the last pinned field, so its
            // reduction shows only in the totals above.
            - if pinned > 464 {
                COMMAND_LOOP_REDUCTION
            } else {
                0
            }
            + if pinned > 2800 { debug_extra } else { 0 }
            + if pinned > 3264 { INTERACTIVE_EXTRA } else { 0 }
            + if pinned > 3536 { MINIBUFFER_EXTRA } else { 0 }
            + if pinned > 4792 {
                WAIT_GATE_EXTRA + OBSERVATION_EXTRA
            } else {
                0
            }
    };
    let moved: Vec<String> = table
        .iter()
        .filter(|(expected, actual, _)| adjusted(*expected) != *actual)
        .map(|(expected, actual, name)| format!("{name}: {} -> {actual}", adjusted(*expected)))
        .collect();
    assert!(moved.is_empty(), "Context fields moved: {moved:#?}");

    // N6 (`#22418`): pin `role` and `wait_reading_process_output_depth` inside
    // the 7-byte alignment hole between `display_var_fingerprint_memo_active`
    // and `quit_suspensions` so neither can drift or grow `size_of::<Context>()`.
    let memo_active_off = offset_of!(Context, display_var_fingerprint_memo_active);
    assert_eq!(
        offset_of!(Context, role),
        memo_active_off + 1,
        "Context::role must stay packed at +1 after display_var_fingerprint_memo_active"
    );
    assert_eq!(
        offset_of!(Context, wait_reading_process_output_depth),
        memo_active_off + 4,
        "Context::wait_reading_process_output_depth must stay packed at +4 after display_var_fingerprint_memo_active"
    );
    assert_eq!(
        offset_of!(Context, quit_suspensions),
        memo_active_off + 8,
        "Context::quit_suspensions must stay at +8 after display_var_fingerprint_memo_active"
    );
}
