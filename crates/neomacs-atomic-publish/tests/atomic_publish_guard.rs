//! Fail-closed syn guard for atomic publication.
//!
//! Every workspace member except this crate is parsed. The visitor flags:
//! - `persist` and `persist_noclobber`, as methods and as path calls
//!   (`NamedTempFile::persist(file, dest)` included);
//! - `rename` reached as `fs::rename`, `std::fs::rename`, a name imported from
//!   `std::fs` (`use std::fs::rename` and `use std::fs::*`), or through a
//!   module alias (`use std::fs as sfs; sfs::rename(..)`);
//! - `keep` followed, in the same function, by one of those renames (the
//!   tempfile `into_temp_path` + `keep` bypass);
//! - `fs::write` / `std::fs::write` whose destination does not look like a
//!   temporary path, outside tests;
//! - `File::create` and `OpenOptions::…open` on non-temporary paths, and
//!   `fs::copy` whose destination is non-temporary, outside tests;
//! - a bare function value (`let rename = std::fs::rename; rename(a, b)`).
//!
//! `std::fs::write` truncates in place. That is not the Windows
//! `MoveFileExW` replace bug, but a non-temporary write is still a publisher
//! until it is named. Publication goes through `write_atomically`. An in-place
//! truncation (a log, a generated source, a user file, fixture bytes) stays
//! only when `EXEMPT` names that function and says why. A listed exception
//! that matches nothing fails the test, so the list cannot drift.

use std::path::{Path, PathBuf};
use syn::visit::{self, Visit};

struct Exemption {
    path: &'static str,
    function: &'static str,
    kind: &'static str,
    reason: &'static str,
}

/// Shared clause for an in-place `fs::write` exemption. The call truncates
/// its destination. It is not the Windows rename-replace bug. A new
/// non-temporary write still fails this test until its function is listed.
const IN_PLACE_WRITE_REASON: &str =
    "in-place fs::write truncates; it is not rename-replace publication.";

/// Call-site exceptions. `function` is the enclosing item, or `"<module>"`
/// for a call that sits outside a function.
const EXEMPT: &[Exemption] = &[
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/fileio/mod.rs",
        function: "rename_file",
        kind: "rename",
        reason: "Elisp rename-file helper used by tests. This is a user-level move, not artifact publication.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/fileio/mod.rs",
        function: "builtin_rename_file",
        kind: "rename",
        reason: "Elisp `rename-file` primitive. GNU moves the path the user named; it is not the publication seam.",
    },
    Exemption {
        path: "crates/xtask/src/info_manuals.rs",
        function: "publish",
        kind: "rename",
        reason: "Directory backup and restore around `publish_staged_path`. The publication itself uses the seam; these renames move the previous tree aside and back.",
    },
    Exemption {
        path: "crates/xtask/src/info_manuals.rs",
        function: "a_symlinked_info_directory_is_not_trusted",
        kind: "rename",
        reason: "The test moves the published Info directory aside and replaces it with a symlink so the planner's refusal to follow that link is the event under test.",
    },
    Exemption {
        path: "crates/xtask/src/info_manuals.rs",
        function: "a_symlinked_stamp_or_manifest_is_not_trusted",
        kind: "rename",
        reason: "The test moves the stamp and manifest aside and replaces each with a symlink so the planner's refusal to follow those links is the event under test.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/pinned/tests/pinned_test.rs",
        function: "post_rename_retry_unlinks_raced_symlink_without_following_it",
        kind: "rename",
        reason: "Injected rename callback. The production caller passes the seam; this callback is the race the test asserts.",
    },
    Exemption {
        path: "crates/neomacs-layout-engine/src/font/tests/otf_cache_test.rs",
        function: "replacement_in_place_changes_and_failures_do_not_pin_stale_metadata",
        kind: "rename",
        reason: "The test replaces a font file to observe cache invalidation. The rename is the stimulus, not artifact publication.",
    },
    Exemption {
        path: "crates/neovm-core/src/emacs_core/tests/moved_eval/emacs_core/lisp/native/builtins/file_notify/tests/native_runtime_test.rs",
        function: "kqueue_directory_rename_reports_both_relative_names",
        kind: "rename",
        reason: "File-notify stimulus. The test renames a directory so the watch reports both relative names.",
    },
    Exemption {
        path: "crates/neovm-core/src/emacs_core/tests/moved_eval/emacs_core/lisp/native/builtins/file_notify/tests/native_runtime_test.rs",
        function: "windows_file_watch_preserves_a_rename_to_a_different_name",
        kind: "rename",
        reason: "File-notify stimulus. The test renames a watched file so the Windows watch delivers the new name.",
    },
    Exemption {
        path: "crates/neovm-core/src/emacs_core/tests/moved_eval/emacs_core/lisp/native/builtins/file_notify/tests/native_runtime_test.rs",
        function: "windows_recursive_watch_delivers_an_ordered_rename_pair",
        kind: "rename",
        reason: "File-notify stimulus. The test renames a file so the recursive Windows watch delivers an ordered pair.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/lisp/native/builtins/file_notify/tests/native_runtime_class_b_driver.rs",
        function: "run_inotify_rename_delivers_an_ordered_cookie_pair_fixture",
        kind: "rename",
        reason: "File-notify stimulus. The fixture renames a file so inotify delivers an ordered cookie pair.",
    },
    Exemption {
        path: "crates/neomacs-gui-tests/src/bin/neomacs-font-xwayland-parity.rs",
        function: "editor",
        kind: "write",
        reason: "XWayland parity harness log. The file is created in this run's artifact directory.",
    },
    Exemption {
        path: "crates/neomacs-gui-tests/src/bin/neomacs-font-xwayland-parity.rs",
        function: "observe",
        kind: "write",
        reason: "XWayland parity observation log. The file is created in this run's artifact directory.",
    },
    Exemption {
        path: "crates/neomacs-gui-tests/src/bin/neomacs-font-xwayland-parity.rs",
        function: "run",
        kind: "write",
        reason: "XWayland parity phase file. The file is created in this run's artifact directory.",
    },
    Exemption {
        path: "crates/neomacs-gui-tests/src/bin/neomacs-font-xwayland-parity.rs",
        function: "stop",
        kind: "write",
        reason: "XWayland parity stop marker in this run's artifact directory. It is a test phase file, not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-gui-tests/src/lib.rs",
        function: "run_with_owned_scratch",
        kind: "write",
        reason: "GUI harness scratch file. The directory is created for this run and removed with it.",
    },
    Exemption {
        path: "crates/neomacs-gui-tests/src/telega_fixture/scenario.rs",
        function: "write",
        kind: "write",
        reason: "Synthetic Telega avatar written into the fixture directory for this scenario.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/config_env/common.rs",
        function: "pin_packages_for_host",
        kind: "write",
        reason: "Fixture package pin written into a new tree. The inventory and manifest that seal that tree use write_atomically.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/config_env/common.rs",
        function: "pin_straight_repos",
        kind: "write",
        reason: "Fixture straight-repo pin written into a new tree. The inventory and manifest that seal that tree use write_atomically.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/config_env/doom.rs",
        function: "materialize",
        kind: "write",
        reason: "Doom fixture content written into a new tree before seal. The seal records use write_atomically.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/config_env/spacemacs.rs",
        function: "materialize",
        kind: "write",
        reason: "Spacemacs fixture content written into a new tree before seal. The seal records use write_atomically.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/display.rs",
        function: "start_sway",
        kind: "write",
        reason: "Private Sway config and renderer request for a compositor this function starts. The files are not a shared published artifact.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/packages/mod.rs",
        function: "write_startup_file",
        kind: "write",
        reason: "Per-suite startup.el written into a directory the caller just created. The content-addressed package cache uses the seam.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/packages/source_lock.rs",
        function: "prepare_auctex_runtime_tree",
        kind: "write",
        reason: "Generated AUCTeX runtime files inside a cache tree this function creates. The ready marker is published through the seam.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/packages/source_lock.rs",
        function: "prepare_cached_source_artifact_with_tools",
        kind: "write",
        reason: "Generated source-build inputs inside a cache tree. The ready and origin markers are published through the seam.",
    },
    Exemption {
        path: "crates/neomacs-melpa-test-support/src/clatter_notification.rs",
        function: "start",
        kind: "write",
        reason: "Notification fixture script written into the support directory for this case.",
    },
    Exemption {
        path: "crates/neomacs-melpa-test-support/src/clatter_notification.rs",
        function: "write_client_script",
        kind: "write",
        reason: "Notification client script written into the support directory for this case.",
    },
    Exemption {
        path: "crates/neomacs-melpa-test-support/src/prepared_package_set.rs",
        function: "write_startup_file",
        kind: "write",
        reason: "MELPA fixture startup file written into a directory this test creates.",
    },
    Exemption {
        path: "crates/neomacs-melpa-tests/src/clatter_notification_tests.rs",
        function: "run_notification_case",
        kind: "write",
        reason: "Notification case fixture written into the case directory.",
    },
    Exemption {
        path: "crates/neomacs-melpa-tests/src/gui_parity_tests/support.rs",
        function: "prepare_config",
        kind: "write",
        reason: "GUI parity config written into the case directory.",
    },
    Exemption {
        path: "crates/neomacs-melpa-tests/src/gui_parity_tests/support.rs",
        function: "run_editor",
        kind: "write",
        reason: "GUI parity editor fixture written into the case directory.",
    },
    Exemption {
        path: "crates/neomacs-melpa-tests/src/lib.rs",
        function: "run_direct_editor_probe",
        kind: "write",
        reason: "Direct editor probe fixture written into the probe directory.",
    },
    Exemption {
        path: "crates/neomacs-melpa-tests/src/lib.rs",
        function: "run_phase_with_validation",
        kind: "write",
        reason: "Phase fixture written into the phase directory for this validation run.",
    },
    Exemption {
        path: "crates/neomacs-melpa-tests/src/parity_tests/etaf_preview/mod.rs",
        function: "controlled_ffmpeg_exec_dir",
        kind: "write",
        reason: "Stand-in ffmpeg written into a directory this test creates.",
    },
    Exemption {
        path: "crates/neomacs-melpa-tests/src/parity_tests/etaf_video_studio/mod.rs",
        function: "cli_path",
        kind: "write",
        reason: "Stand-in CLI written into a directory this test creates.",
    },
    Exemption {
        path: "crates/neomacs-parity-reference/src/tests.rs",
        function: "new",
        kind: "write",
        reason: "Planted parity-reference fixture in a fresh directory. The pin tool itself uses write_atomically.",
    },
    Exemption {
        path: "crates/neomacs-parity-reference/src/tests.rs",
        function: "port_stub",
        kind: "write",
        reason: "Planted executable stub in a fresh directory for the pin tests.",
    },
    Exemption {
        path: "crates/neomacs-parity-reference/src/tests.rs",
        function: "write_manifest",
        kind: "write",
        reason: "Planted pin fixture for the shell attestor. The file is created in a fresh directory; the pin tool uses write_atomically.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness.rs",
        function: "collect",
        kind: "write",
        reason: "perf-report text written into the profile directory this capture created.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness.rs",
        function: "write_process_output",
        kind: "write",
        reason: "Adapter stdout and stderr logs written into the run directory this call created.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/bounded_search.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario Lisp written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/builtin_call.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario Lisp written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/bytecode.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario Lisp written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/editor_workload.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario Lisp written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/editor_workload/magit_repository.rs",
        function: "prepare_magit_repository",
        kind: "write",
        reason: "Magit fixture files written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/editor_workload/magit_repository.rs",
        function: "prepare_working_magit_repository",
        kind: "write",
        reason: "Magit working-tree fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/elisp_benchmarks.rs",
        function: "prepare",
        kind: "write",
        reason: "Benchmark fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/green_ping_pong.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/mx_tab.rs",
        function: "prepare_with",
        kind: "write",
        reason: "Scenario fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/org_journal_open.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/org_journal_open.rs",
        function: "prepare_org_journal_repository",
        kind: "write",
        reason: "Org-journal fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/rust_lsp.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/scrolling.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/search_shape.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/sustained_native_video.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/vm_loop.rs",
        function: "prepare",
        kind: "write",
        reason: "Scenario fixture written into a repository this prepare creates.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/suite.rs",
        function: "suite",
        kind: "write",
        reason: "Copy of the previous suite artifact into a directory this call just created.",
    },
    Exemption {
        path: "crates/neomacs-test-oracle/src/gnu_tests.rs",
        function: "new",
        kind: "write",
        reason: "Fake GNU Emacs executable and dump planted in a fresh directory.",
    },
    Exemption {
        path: "crates/neomacs-tui-tests/src/git_fixture.rs",
        function: "create",
        kind: "write",
        reason: "Git fixture file contents written into a repository this create builds.",
    },
    Exemption {
        path: "crates/neomacs-tui-tests/src/lib.rs",
        function: "new",
        kind: "write",
        reason: "TUI fixture file written into a directory this test creates.",
    },
    Exemption {
        path: "crates/neomacs-tui-tests/src/pair.rs",
        function: "write_home_file",
        kind: "write",
        reason: "HOME fixture file for one TUI pair. The directory is isolated to that pair.",
    },
    Exemption {
        path: "crates/neomacs-tui-tests/src/pair.rs",
        function: "write_shared_file_in",
        kind: "write",
        reason: "Shared TUI fixture file written into a directory the pair owns.",
    },
    Exemption {
        path: "crates/neovm-display/src/emacs_core/display/xdisp/mod.rs",
        function: "builtin_neomacs_write_frame_snapshot",
        kind: "write",
        reason: "Debug frame snapshot written to the path the caller named. It is a one-shot dump, not artifact publication.",
    },
    Exemption {
        path: "crates/neovm-edit/src/emacs_core/editing/bookmark/mod.rs",
        function: "builtin_bookmark_save",
        kind: "write",
        reason: "Elisp bookmark-save. GNU write-region truncates the user's bookmark file; this is that primitive, not the publication seam.",
    },
    Exemption {
        path: "crates/neovm-gnu-ledgers/src/lib.rs",
        function: "generate",
        kind: "write",
        reason: "Build-time ledger source generated into the crate. It is not a runtime published artifact.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/callproc/mod.rs",
        function: "write_output_target_in_state",
        kind: "write",
        reason: "Elisp process output file. GNU writes the bytes the process produced to the path the user named.",
    },
    Exemption {
        path: "crates/neovm-text/src/emacs_core/text/syntax/parse_cache.rs",
        function: "write_stats_file",
        kind: "write",
        reason: "Parser-cache statistics log. The file is a diagnostic dump, not a published artifact.",
    },
    Exemption {
        path: "crates/neovm-value/src/tagged/gc/mutator_registration/restricted_lisp.rs",
        function: "a8_throughput_rows",
        kind: "write",
        reason: "Benchmark TSV written for a local measurement run.",
    },
    Exemption {
        path: "crates/xtask/src/info_manuals.rs",
        function: "build",
        kind: "write",
        reason: "emacsver.texi written into a tempdir stage. The published Info directory is moved by publish through the seam.",
    },
    Exemption {
        path: "crates/xtask/src/info_manuals.rs",
        function: "write_stamp",
        kind: "write",
        reason: "Input stamp written inside the staged Info directory. publish moves that directory onto the destination through the seam.",
    },
    Exemption {
        path: "crates/xtask/src/main.rs",
        function: "scan_compile_main_load_dependencies",
        kind: "write",
        reason: "Load-scan program and source list written into a tempdir. Those paths are not published.",
    },
    Exemption {
        path: "crates/neomacs-gui-tests/src/bin/neomacs-font-xwayland-parity.rs",
        function: "run",
        kind: "copy",
        reason: "GUI test fixture or log owned by the test harness; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-gui-tests/src/bin/neomacs-font-xwayland-parity.rs",
        function: "spawn",
        kind: "write",
        reason: "GUI test fixture or log owned by the test harness; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-gui-tests/src/telega_fixture/mock.rs",
        function: "install",
        kind: "write",
        reason: "GUI test fixture or log owned by the test harness; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-gui-tests/src/telega_fixture/mock.rs",
        function: "open",
        kind: "write",
        reason: "GUI test fixture or log owned by the test harness; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/config_env/common.rs",
        function: "copy_tree",
        kind: "copy",
        reason: "User configuration materialization into the config tree; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/config_env/spacemacs.rs",
        function: "materialize",
        kind: "copy",
        reason: "User configuration materialization into the config tree; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/display.rs",
        function: "start",
        kind: "write",
        reason: "Compositor or X-server log file owned by the launched process; diagnostic, not published content.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/display.rs",
        function: "start_labwc_headless",
        kind: "write",
        reason: "Compositor or X-server log file owned by the launched process; diagnostic, not published content.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/display.rs",
        function: "start_xvfb_on",
        kind: "write",
        reason: "Compositor or X-server log file owned by the launched process; diagnostic, not published content.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/packages/elpa_archive.rs",
        function: "prepare_cached_package",
        kind: "write",
        reason: "Package or pinned-fixture cache population; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/packages/source_lock.rs",
        function: "prepare_cached_locked_package_plan",
        kind: "copy",
        reason: "Package or pinned-fixture cache population; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/packages/source_lock.rs",
        function: "prepare_cached_locked_package_plan",
        kind: "write",
        reason: "Package or pinned-fixture cache population; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/packages/source_lock.rs",
        function: "prepare_tool_checkout",
        kind: "write",
        reason: "Package or pinned-fixture cache population; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/pinned.rs",
        function: "pinned_file_in_with_fetch",
        kind: "write",
        reason: "Package or pinned-fixture cache population; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/runtime_image.rs",
        function: "lock_beside",
        kind: "write",
        reason: "Runtime-image lock or bounded-command log; coordination/diagnostic, not published content.",
    },
    Exemption {
        path: "crates/neomacs-infra/src/runtime_image.rs",
        function: "run_bounded",
        kind: "write",
        reason: "Runtime-image lock or bounded-command log; coordination/diagnostic, not published content.",
    },
    Exemption {
        path: "crates/neomacs-layout-engine/src/buffer_source/row_route/telemetry.rs",
        function: "route_stats_append_report",
        kind: "write",
        reason: "Diagnostic layout/syntax stats file appended only when the env knob names it; not published content.",
    },
    Exemption {
        path: "crates/neomacs-layout-engine/src/engine.rs",
        function: "layout_frame_rust_with_face_services",
        kind: "write",
        reason: "Diagnostic layout/syntax stats file appended only when the env knob names it; not published content.",
    },
    Exemption {
        path: "crates/neomacs-melpa-test-support/src/tree_sitter_grammar.rs",
        function: "prefetch_cached_tree_sitter_grammar_with_source_directory",
        kind: "write",
        reason: "MELPA test fixture or grammar-cache population; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-melpa-tests/src/gui_parity_tests/support.rs",
        function: "prepare_config",
        kind: "copy",
        reason: "MELPA test fixture or grammar-cache population; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-melpa-tests/src/lib.rs",
        function: "run_package_vc_lifecycle",
        kind: "copy",
        reason: "MELPA test fixture or grammar-cache population; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-melpa-tests/src/parity_tests/robe/mod.rs",
        function: "prepare_robe_runtime",
        kind: "write",
        reason: "MELPA test fixture or grammar-cache population; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-parity-reference/src/tests.rs",
        function: "new",
        kind: "copy",
        reason: "Test fixture: installs a stand-in binary for the parity harness; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/bounded_search.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/builtin_call.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/bytecode.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/editor_workload.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/elisp_benchmarks.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/mx_tab.rs",
        function: "prepare_with",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/org_journal_open.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/org_journal_open.rs",
        function: "prepare_org_journal_repository",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/rust_lsp.rs",
        function: "copy_grammar_libraries",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/rust_lsp.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/scrolling.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/search_shape.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/sustained_native_video.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-perf/src/harness/scenarios/vm_loop.rs",
        function: "prepare",
        kind: "copy",
        reason: "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-test-env/src/fresh_build_stamp.rs",
        function: "with_verification_lock",
        kind: "write",
        reason: "Build-stamp verification lock beside the stamp; coordination, not published content.",
    },
    Exemption {
        path: "crates/neomacs-test-fonts/src/lib.rs",
        function: "extract_verified_fonts",
        kind: "write",
        reason: "Verified font-fixture cache or its lock; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-test-fonts/src/lib.rs",
        function: "open_lock",
        kind: "write",
        reason: "Verified font-fixture cache or its lock; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-test-fonts/src/lib.rs",
        function: "write_all",
        kind: "write",
        reason: "Verified font-fixture cache or its lock; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-tui-tests/src/recording.rs",
        function: "start",
        kind: "write",
        reason: "TUI test recording file owned by the test; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs-video/src/platform/linux/dmabuf/validation_fixture.rs",
        function: "record",
        kind: "write",
        reason: "Validation fixture data recorded by the test; not a published artifact.",
    },
    Exemption {
        path: "crates/neomacs/src/client_daemon.rs",
        function: "open_startup_lock",
        kind: "write",
        reason: "Daemon/TTY lock, log, or device open; not published content.",
    },
    Exemption {
        path: "crates/neomacs/src/daemon.rs",
        function: "prepare",
        kind: "write",
        reason: "Daemon/TTY lock, log, or device open; not published content.",
    },
    Exemption {
        path: "crates/neomacs/src/secondary_tty.rs",
        function: "open",
        kind: "write",
        reason: "Daemon/TTY lock, log, or device open; not published content.",
    },
    Exemption {
        path: "crates/neomacs/src/tty_init.rs",
        function: "open_dev_tty",
        kind: "write",
        reason: "Daemon/TTY lock, log, or device open; not published content.",
    },
    Exemption {
        path: "crates/neovm-core/src/emacs_core/commands/system_entries/mod.rs",
        function: "builtin_redirect_debugging_output",
        kind: "write",
        reason: "GNU redirect-debugging-output: writes the user-named file in place as GNU does.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/lisp/load/mod.rs",
        function: "open_bootstrap_lock_file",
        kind: "write",
        reason: "Bootstrap load lock file; coordination, not published content.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/eval/data/command_loop.rs",
        function: "open_dribble_file",
        kind: "write",
        reason: "Emacs dribble file the user asked for; GNU file primitive, not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/aot.rs",
        function: "link_object_to_so",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/compile.rs",
        function: "jit_profile_emit",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/compile/direct_call/profile.rs",
        function: "export_counter_addresses",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/compile/lowering.rs",
        function: "append_clif_record",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/compile/opt_backend.rs",
        function: "record",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/compile/opt_report.rs",
        function: "late_event",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/compile/opt_report.rs",
        function: "seal",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/parallel/trampoline.rs",
        function: "append_perf_map_entry",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/stats.rs",
        function: "choose",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/stats.rs",
        function: "report_at_exit",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/stats/asm_dump.rs",
        function: "flush",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/stats/exit_snapshot.rs",
        function: "append",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/jit/stats/front_diag.rs",
        function: "flush_at_exit",
        kind: "write",
        reason: "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam.",
    },
    Exemption {
        path: "crates/neovm-eval/src/emacs_core/runtime/pdump/mmap_image.rs",
        function: "write_image",
        kind: "write",
        reason: "GNU-compatible O_RDWR permission probe; the image itself is staged and renamed, not written in place.",
    },
    Exemption {
        path: "crates/neovm-oracle-tests/src/divergence/dbus_native_marshalling.rs",
        function: "start",
        kind: "write",
        reason: "Oracle test sandbox form file or flock inside the test's scratch tree; not a published artifact.",
    },
    Exemption {
        path: "crates/neovm-oracle-tests/src/oracle_sandbox.rs",
        function: "write_form_file",
        kind: "write",
        reason: "Oracle test sandbox form file or flock inside the test's scratch tree; not a published artifact.",
    },
    Exemption {
        path: "crates/neovm-oracle-tests/src/oracle_zygote.rs",
        function: "acquire_flock",
        kind: "write",
        reason: "Oracle test sandbox form file or flock inside the test's scratch tree; not a published artifact.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/callproc/mod.rs",
        function: "builtin_call_process_region_impl",
        kind: "write",
        reason: "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/callproc/mod.rs",
        function: "run_process_command_in_state",
        kind: "write",
        reason: "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/fileio/mod.rs",
        function: "builtin_copy_file",
        kind: "copy",
        reason: "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/fileio/mod.rs",
        function: "copy_dir_recursive",
        kind: "copy",
        reason: "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/fileio/mod.rs",
        function: "copy_file",
        kind: "copy",
        reason: "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/fileio/mod.rs",
        function: "open_auto_save_list_file_stream",
        kind: "write",
        reason: "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/fileio/mod.rs",
        function: "rename_regular_file_by_copy_delete",
        kind: "copy",
        reason: "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/fileio/mod.rs",
        function: "set_file_times_path",
        kind: "write",
        reason: "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/fileio/mod.rs",
        function: "write_bytes_to_file_with_mode",
        kind: "write",
        reason: "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/filelock/mod.rs",
        function: "create_lock_file",
        kind: "write",
        reason: "Emacs lock file: coordination content, not a published artifact.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/platform/w32/filesystem.rs",
        function: "lstat_identity",
        kind: "write",
        reason: "Windows identity query opens the file with access 0 to read its file index; no content is written.",
    },
    Exemption {
        path: "crates/neovm-system/src/emacs_core/system/process/types.rs",
        function: "write_exec_failure_diagnostic_to_tty",
        kind: "write",
        reason: "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam.",
    },
    Exemption {
        path: "crates/neovm-text/src/emacs_core/text/syntax/mod.rs",
        function: "builtin_parse_partial_sexp_6",
        kind: "write",
        reason: "Diagnostic parse-partial-sexp stats file enabled by an env knob; not published content.",
    },
    Exemption {
        path: "crates/neovm-value/src/logging.rs",
        function: "install_first_panic_capture",
        kind: "write",
        reason: "Diagnostic log, census, or telemetry file; not published content.",
    },
    Exemption {
        path: "crates/neovm-value/src/logging.rs",
        function: "open_file_layer",
        kind: "write",
        reason: "Diagnostic log, census, or telemetry file; not published content.",
    },
    Exemption {
        path: "crates/neovm-value/src/tagged/gc/census.rs",
        function: "census_file",
        kind: "write",
        reason: "Diagnostic log, census, or telemetry file; not published content.",
    },
    Exemption {
        path: "crates/neovm-value/src/tagged/gc/memory_telemetry.rs",
        function: "session",
        kind: "write",
        reason: "Diagnostic log, census, or telemetry file; not published content.",
    },
    Exemption {
        path: "crates/xtask/src/gc_stress.rs",
        function: "run_probe",
        kind: "write",
        reason: "GC stress probe output written by xtask; test data, not published content.",
    },
    Exemption {
        path: "crates/xtask/src/main.rs",
        function: "append_leim_ext",
        kind: "write",
        reason: "Build-tooling in-place step on a generated build input or output; shipped artifacts are published through the seam.",
    },
    Exemption {
        path: "crates/xtask/src/main.rs",
        function: "patch_executable_fingerprint_slots",
        kind: "write",
        reason: "Build-tooling in-place step on a generated build input or output; shipped artifacts are published through the seam.",
    },
    Exemption {
        path: "crates/xtask/src/main.rs",
        function: "restore_unchanged",
        kind: "write",
        reason: "Build-tooling in-place step on a generated build input or output; shipped artifacts are published through the seam.",
    },
    Exemption {
        path: "crates/xtask/src/main.rs",
        function: "run_sed_unicode_data_to_output",
        kind: "write",
        reason: "Build-tooling in-place step on a generated build input or output; shipped artifacts are published through the seam.",
    },
    Exemption {
        path: "crates/xtask/src/pgo.rs",
        function: "acquire",
        kind: "write",
        reason: "PGO tooling lock, recorded profile data, or staged product copies for a profiling build; not shipped artifacts.",
    },
    Exemption {
        path: "crates/xtask/src/pgo.rs",
        function: "copy_products",
        kind: "copy",
        reason: "PGO tooling lock, recorded profile data, or staged product copies for a profiling build; not shipped artifacts.",
    },
    Exemption {
        path: "crates/xtask/src/pgo.rs",
        function: "recorded",
        kind: "write",
        reason: "PGO tooling lock, recorded profile data, or staged product copies for a profiling build; not shipped artifacts.",
    },
    Exemption {
        path: "crates/xtask/src/pgo.rs",
        function: "run",
        kind: "copy",
        reason: "PGO tooling lock, recorded profile data, or staged product copies for a profiling build; not shipped artifacts.",
    },
    Exemption {
        path: "crates/neomacs-display-protocol/src/input_latency.rs",
        function: "observed",
        kind: "write",
        reason: "Diagnostic input-latency report file; not published content.",
    },
    Exemption {
        path: "crates/neomacs-display-runtime/src/backend/tty/damage.rs",
        function: "append_report_line",
        kind: "write",
        reason: "TTY damage diagnostic report; not published content.",
    },
];

struct FsImports {
    /// `std::fs` module aliases (`use std::fs as sfs;` or `{self as sfs}`).
    module_aliases: Vec<String>,
    rename: Vec<String>,
    write: Vec<String>,
    copy: Vec<String>,
}

impl FsImports {
    /// True when `name` is the `std::fs` module itself or an alias of it.
    fn is_fs_module(&self, name: &str) -> bool {
        name == "fs" || self.module_aliases.iter().any(|alias| alias == name)
    }
}

struct GuardVisitor<'a> {
    file: &'a str,
    imports: FsImports,
    fn_stack: Vec<String>,
    in_test: bool,
    saw_rename: bool,
    saw_keep: bool,
    rename_exempt: bool,
    skipped_in_place_writes: usize,
    hits: Vec<String>,
    used_exemptions: Vec<bool>,
}

impl<'a> GuardVisitor<'a> {
    fn function_name(&self) -> String {
        self.fn_stack
            .last()
            .cloned()
            .unwrap_or_else(|| "<module>".to_owned())
    }

    fn exempt(&mut self, kind: &str) -> bool {
        let function = self.function_name();
        let mut matched = false;
        for (index, exemption) in EXEMPT.iter().enumerate() {
            if exemption.path == self.file
                && exemption.function == function
                && exemption.kind == kind
            {
                self.used_exemptions[index] = true;
                matched = true;
            }
        }
        matched
    }

    fn flag(&mut self, kind: &str, rendered: String) {
        if self.exempt(kind) {
            return;
        }
        self.hits.push(format!(
            "{} in `{}`: {rendered}",
            self.function_name(),
            kind
        ));
    }
}

fn path_idents(expr: &syn::Expr) -> Vec<String> {
    struct Collect(Vec<String>);
    impl<'ast> Visit<'ast> for Collect {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            self.0.push(ident.to_string().to_lowercase());
        }
    }
    let mut collect = Collect(Vec::new());
    collect.visit_expr(expr);
    collect.0
}

fn looks_temporary(expr: &syn::Expr) -> bool {
    path_idents(expr).iter().any(|ident| {
        ident.contains("tmp")
            || ident.contains("temp")
            || ident.contains("staged")
            || ident.contains("staging")
            || ident.contains("partial")
            || ident.contains("scratch")
    })
}

fn is_publication_write(function: &str, expr: &syn::Expr) -> bool {
    let function = function.to_lowercase();
    // A name containing `publish` is an artifact publisher and cannot be
    // exempted. `seal`/`marker` are only decisive on the destination, because
    // diagnostic functions use those words for report events (e.g. a JIT
    // optimization-report "seal" event).
    if function.contains("publish") {
        return true;
    }
    path_idents(expr).iter().any(|ident| {
        ident.contains("ready")
            || ident.contains("marker")
            || ident.contains("manifest")
            || ident.contains("inventory")
            || ident.contains("seal")
    })
}

fn attrs_mark_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if attr.path().is_ident("test") {
            return true;
        }
        if attr.path().is_ident("cfg") {
            let mut is_test = false;
            let _ = attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("test") {
                    is_test = true;
                }
                Ok(())
            });
            return is_test;
        }
        false
    })
}

fn collect_std_fs(tree: &syn::UseTree, prefix: &[String], imports: &mut FsImports) {
    match tree {
        syn::UseTree::Path(path) => {
            let mut next = prefix.to_vec();
            next.push(path.ident.to_string());
            collect_std_fs(&path.tree, &next, imports);
        }
        syn::UseTree::Group(group) => {
            for item in &group.items {
                collect_std_fs(item, prefix, imports);
            }
        }
        syn::UseTree::Name(name) => record_std_fs(prefix, &name.ident.to_string(), imports),
        syn::UseTree::Rename(rename) => {
            let renamed = rename.rename.to_string();
            // `use std::fs as sfs;` parses as Path(std) -> Rename(fs as sfs).
            if prefix == ["std"] && rename.ident == "fs" {
                imports.module_aliases.push(renamed);
                return;
            }
            if prefix == ["std", "fs"] {
                // `use std::fs::{self as sfs};`
                if rename.ident == "fs" || rename.ident == "self" {
                    imports.module_aliases.push(renamed.clone());
                }
                if rename.ident == "rename" {
                    imports.rename.push(renamed.clone());
                }
                if rename.ident == "write" {
                    imports.write.push(renamed.clone());
                }
                if rename.ident == "copy" {
                    imports.copy.push(renamed);
                }
            }
        }
        syn::UseTree::Glob(_) => {
            if prefix == ["std", "fs"] {
                imports.rename.push("rename".to_owned());
                imports.write.push("write".to_owned());
                imports.copy.push("copy".to_owned());
            }
        }
    }
}

fn record_std_fs(prefix: &[String], local_name: &str, imports: &mut FsImports) {
    if prefix == ["std", "fs"] {
        match local_name {
            "rename" => imports.rename.push(local_name.to_owned()),
            "write" => imports.write.push(local_name.to_owned()),
            "copy" => imports.copy.push(local_name.to_owned()),
            _ => {}
        }
    }
}

fn call_segments(call: &syn::ExprCall) -> Option<Vec<String>> {
    let syn::Expr::Path(path) = &*call.func else {
        return None;
    };
    Some(
        path.path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect(),
    )
}

impl<'ast> Visit<'ast> for GuardVisitor<'_> {
    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        collect_std_fs(&node.tree, &[], &mut self.imports);
        visit::visit_item_use(self, node);
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        let entered = attrs_mark_test(&node.attrs) || node.ident == "tests";
        let previous = self.in_test;
        if entered {
            self.in_test = true;
        }
        visit::visit_item_mod(self, node);
        self.in_test = previous;
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.enter_fn(
            &node.sig.ident.to_string(),
            attrs_mark_test(&node.attrs),
            |this| {
                visit::visit_item_fn(this, node);
            },
        );
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.enter_fn(
            &node.sig.ident.to_string(),
            attrs_mark_test(&node.attrs),
            |this| {
                visit::visit_impl_item_fn(this, node);
            },
        );
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let name = node.method.to_string();
        if matches!(name.as_str(), "persist" | "persist_noclobber") && node.args.len() == 1 {
            self.flag(&name, format!("direct `.{name}(...)` call"));
        }
        if name == "keep" && node.args.is_empty() {
            self.saw_keep = true;
        }
        if name == "open"
            && node.args.len() == 1
            && !self.in_test
            && path_idents(&node.receiver)
                .iter()
                .any(|ident| ident == "openoptions" || ident == "options")
            && !looks_temporary(&node.args[0])
        {
            // `OpenOptions::new().…open(final_path)` (or `File::options()`)
            // creates or truncates the destination in place, the same class as
            // `fs::write`.
            self.flag(
                "write",
                format!(
                    "`OpenOptions::…open(...)` creates or truncates a non-temporary path; use write_atomically or add an exemption ({IN_PLACE_WRITE_REASON})"
                ),
            );
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_local(&mut self, node: &'ast syn::Local) {
        // A bare function value: `let f = std::fs::rename; f(a, b)`.
        if let syn::Pat::Ident(pat) = &node.pat
            && let Some(init) = &node.init
            && let syn::Expr::Path(path) = &*init.expr
        {
            let segs: Vec<String> = path
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect();
            let last = segs.last().map(String::as_str).unwrap_or("");
            let previous_is_fs = segs
                .len()
                .checked_sub(2)
                .is_some_and(|index| self.imports.is_fs_module(&segs[index]));
            let local = pat.ident.to_string();
            if last == "rename"
                && (previous_is_fs || self.imports.rename.iter().any(|name| name == last))
            {
                self.imports.rename.push(local);
            } else if last == "write"
                && (previous_is_fs || self.imports.write.iter().any(|name| name == last))
            {
                self.imports.write.push(local);
            } else if last == "copy"
                && (previous_is_fs || self.imports.copy.iter().any(|name| name == last))
            {
                self.imports.copy.push(local);
            }
        }
        visit::visit_local(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let Some(segs) = call_segments(node) {
            let last = segs.last().map(String::as_str).unwrap_or("");
            let previous = segs.len().checked_sub(2).map(|index| segs[index].as_str());
            let previous_is_fs = previous.is_some_and(|name| self.imports.is_fs_module(name));
            if matches!(last, "persist" | "persist_noclobber") {
                self.flag(last, format!("direct `{}` call", segs.join("::")));
            } else if (last == "rename" && previous_is_fs)
                || self.imports.rename.iter().any(|name| name == last)
            {
                self.saw_rename = true;
                if self.exempt("rename") {
                    self.rename_exempt = true;
                } else {
                    self.hits.push(format!(
                        "{} in `rename`: direct `{}` call",
                        self.function_name(),
                        segs.join("::")
                    ));
                }
            } else if ((last == "write" && previous_is_fs)
                || self.imports.write.iter().any(|name| name == last))
                && !self.in_test
                && node.args.first().is_some_and(|arg| !looks_temporary(arg))
            {
                if is_publication_write(&self.function_name(), &node.args[0]) {
                    // A publication-shaped write cannot be exempted. The
                    // function has to call `write_atomically`.
                    self.hits.push(format!(
                        "{} in `write`: direct `{}` publishes a stable path; use write_atomically",
                        self.function_name(),
                        segs.join("::")
                    ));
                } else if self.exempt("write") {
                    self.skipped_in_place_writes += 1;
                } else {
                    self.flag(
                        "write",
                        format!(
                            "direct `{}` writes a non-temporary path; use write_atomically or add an exemption ({IN_PLACE_WRITE_REASON})",
                            segs.join("::")
                        ),
                    );
                }
            } else if last == "create"
                && previous == Some("File")
                && !self.in_test
                && node.args.len() == 1
                && !looks_temporary(&node.args[0])
            {
                // `File::create(final_path)` truncates the destination in
                // place, the same class as `fs::write`.
                if is_publication_write(&self.function_name(), &node.args[0]) {
                    self.hits.push(format!(
                        "{} in `write`: direct `{}` truncates a stable path; use write_atomically",
                        self.function_name(),
                        segs.join("::")
                    ));
                } else if self.exempt("write") {
                    self.skipped_in_place_writes += 1;
                } else {
                    self.flag(
                        "write",
                        format!(
                            "direct `{}` truncates a non-temporary path; use write_atomically or add an exemption ({IN_PLACE_WRITE_REASON})",
                            segs.join("::")
                        ),
                    );
                }
            } else if ((last == "copy" && previous_is_fs)
                || self.imports.copy.iter().any(|name| name == last))
                && !self.in_test
                && node.args.len() >= 2
                && !looks_temporary(&node.args[1])
            {
                let destination = &node.args[node.args.len() - 1];
                if is_publication_write(&self.function_name(), destination) {
                    self.hits.push(format!(
                        "{} in `copy`: direct `{}` publishes a stable path; use write_atomically",
                        self.function_name(),
                        segs.join("::")
                    ));
                } else if self.exempt("copy") {
                    self.skipped_in_place_writes += 1;
                } else {
                    self.flag(
                        "copy",
                        format!(
                            "direct `{}` writes a non-temporary destination; use write_atomically or add an exemption",
                            segs.join("::")
                        ),
                    );
                }
            }
        }
        visit::visit_expr_call(self, node);
    }
}

impl GuardVisitor<'_> {
    fn enter_fn(&mut self, name: &str, test_fn: bool, body: impl FnOnce(&mut Self)) {
        let rename_before = self.saw_rename;
        let keep_before = self.saw_keep;
        let exempt_before = self.rename_exempt;
        self.saw_rename = false;
        self.saw_keep = false;
        self.rename_exempt = false;
        self.fn_stack.push(name.to_owned());
        let previous = self.in_test;
        if test_fn {
            self.in_test = true;
        }
        body(self);
        if self.saw_keep && self.saw_rename && !self.rename_exempt {
            self.hits.push(format!(
                "{} in `keep`: `keep()` paired with rename",
                self.function_name()
            ));
        }
        self.in_test = previous;
        self.fn_stack.pop();
        self.saw_rename = rename_before;
        self.saw_keep = keep_before;
        self.rename_exempt = exempt_before;
    }
}

fn workspace_members(workspace_root: &Path) -> Vec<String> {
    let manifest = workspace_root.join("Cargo.toml");
    let content = std::fs::read_to_string(&manifest)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", manifest.display()));
    let mut members = Vec::new();
    let mut in_members = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("members = [") {
            in_members = true;
            continue;
        }
        if in_members {
            if trimmed.starts_with(']') {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix('"')
                && let Some((member, _)) = rest.split_once('"')
            {
                members.push(member.to_owned());
            }
        }
    }
    assert!(
        !members.is_empty(),
        "failed to parse workspace members from {}",
        manifest.display()
    );
    members
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("failed to read directory {}: {error}", dir.display()));
    for entry in entries {
        let entry =
            entry.unwrap_or_else(|error| panic!("dir entry error in {}: {error}", dir.display()));
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "fixtures") {
                continue;
            }
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_direct_tempfile_persist_or_staged_rename_outside_atomic_publish_seam() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");

    let members = workspace_members(workspace_root);
    let mut violations = Vec::new();
    let mut skipped_in_place_writes = 0usize;
    let mut checked_crates = 0usize;
    let mut used = vec![false; EXEMPT.len()];
    for member in &members {
        if member == "crates/neomacs-atomic-publish" {
            continue;
        }
        let src_dir = workspace_root.join(member).join("src");
        assert!(
            src_dir.is_dir(),
            "workspace member {member} is missing expected src directory {}",
            src_dir.display()
        );
        checked_crates += 1;
        let mut files = Vec::new();
        collect_rs_files(&src_dir, &mut files);
        for file in files {
            let rel = file
                .strip_prefix(workspace_root)
                .expect("under workspace root")
                .to_string_lossy()
                .replace('\\', "/");
            let file_is_test = rel.contains("/tests/") || rel.ends_with("_test.rs");
            let content = std::fs::read_to_string(&file)
                .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
            let parsed = syn::parse_file(&content)
                .unwrap_or_else(|error| panic!("parse {}: {error}", file.display()));
            let mut visitor = GuardVisitor {
                file: &rel,
                imports: FsImports {
                    module_aliases: Vec::new(),
                    rename: Vec::new(),
                    write: Vec::new(),
                    copy: Vec::new(),
                },
                fn_stack: Vec::new(),
                in_test: file_is_test,
                saw_rename: false,
                saw_keep: false,
                rename_exempt: false,
                skipped_in_place_writes: 0,
                hits: Vec::new(),
                used_exemptions: vec![false; EXEMPT.len()],
            };
            visitor.visit_file(&parsed);
            for (index, used_here) in visitor.used_exemptions.iter().enumerate() {
                if *used_here {
                    used[index] = true;
                }
            }
            skipped_in_place_writes += visitor.skipped_in_place_writes;
            for hit in visitor.hits {
                violations.push(format!("{rel}: {hit}"));
            }
        }
    }
    assert!(
        skipped_in_place_writes > 0,
        "the in-place write category saw no calls; {IN_PLACE_WRITE_REASON}"
    );

    let expected = members.len() - 1;
    assert_eq!(
        checked_crates, expected,
        "every workspace member except neomacs-atomic-publish must be checked"
    );
    let stale: Vec<_> = EXEMPT
        .iter()
        .enumerate()
        .filter(|(index, _)| !used[*index])
        .map(|(_, exemption)| {
            format!(
                "{} {} `{}`: {}",
                exemption.path, exemption.kind, exemption.function, exemption.reason
            )
        })
        .collect();
    assert!(
        stale.is_empty(),
        "exemption listed a call site that does not exist:\n{}",
        stale.join("\n")
    );
    violations.sort();
    assert!(
        violations.is_empty(),
        "found unguarded publication calls outside neomacs-atomic-publish:\n{}",
        violations.join("\n")
    );
}

/// Run the guard visitor over synthetic source, so the fail-closed shapes have
/// their own negative cases independent of the workspace.
#[cfg(test)]
fn synthetic_hits(source: &str) -> Vec<String> {
    let parsed = syn::parse_file(source).expect("parse synthetic guard case");
    let mut visitor = GuardVisitor {
        file: "<synthetic>",
        imports: FsImports {
            module_aliases: Vec::new(),
            rename: Vec::new(),
            write: Vec::new(),
            copy: Vec::new(),
        },
        fn_stack: Vec::new(),
        in_test: false,
        saw_rename: false,
        saw_keep: false,
        rename_exempt: false,
        skipped_in_place_writes: 0,
        hits: Vec::new(),
        used_exemptions: vec![false; EXEMPT.len()],
    };
    visitor.visit_file(&parsed);
    visitor.hits
}

#[cfg(test)]
mod synthetic_guard_cases {
    use super::synthetic_hits;

    #[test]
    fn detects_std_fs_module_aliases_and_direct_publishers() {
        let hits = synthetic_hits(
            r#"
            use std::fs as sfs;
            use std::fs::{self as fsx};
            use std::fs::File;
            fn publish_report() {
                sfs::rename("staged", "final");
                fsx::write("final", b"x");
                let _ = File::create("final");
                std::fs::copy("staged", "final");
            }
            fn open_options() {
                let _ = std::fs::OpenOptions::new().write(true).open("final");
            }
            "#,
        );
        for needle in [
            "sfs::rename",
            "fsx::write",
            "File::create",
            "fs::copy",
            "OpenOptions",
        ] {
            assert!(
                hits.iter().any(|hit| hit.contains(needle)),
                "guard missed {needle}: {hits:?}"
            );
        }
    }

    #[test]
    fn detects_a_bare_rename_function_value() {
        let hits = synthetic_hits(
            r#"
            fn move_artifact() {
                let publish = std::fs::rename;
                publish("staged", "final");
            }
            "#,
        );
        assert!(
            hits.iter().any(|hit| hit.contains("`rename`")),
            "guard missed the bare `std::fs::rename` function value: {hits:?}"
        );
    }
}
