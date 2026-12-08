//! Attested GUI oracle for display-variable cache freshness across `let`
//! bind/unwind, `setq-local`, `kill-local-variable`, `kill-all-local-variables`,
//! buffer switch, and thread switch.
//!
//! GNU Emacs 31.1 (`src/indent.c:2203-2350`, `src/xdisp.c:20535-20566`,
//! `src/eval.c:3597-3677, 3806-3957`, `src/thread.c:87-134`) reads live
//! display-variable values directly in `start_display` / `init_iterator` and
//! swaps dynamic bindings on thread switch via `specpdl_unrewind`. Neomacs
//! caches layout rows keyed by `display_var_change_count`, so every
//! display-affecting variable transition must invalidate that counter.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> String {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/display-var-let-cache-oracle.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new("display-var-let-cache-oracle", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_DV_CACHE_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("GSETTINGS_BACKEND", "memory");
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("DV-CACHE-PASS"), "{context}");
    output
        .lines()
        .next()
        .unwrap_or_else(|| panic!("missing result line\n{context}"))
        .to_owned()
}

#[test]
fn display_var_let_bind_unwind_and_thread_switch_match_gnu_gui_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-display-var-let-cache-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));

    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("gnu-session"))
        .unwrap();
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-display_var_let_cache_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(
        &root,
        &run_scratch_1,
        GuiBackend::LinuxX11,
        oracle.executable_path(),
        &gnu_session.env(),
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-display_var_let_cache_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(
        &root,
        &run_scratch_2,
        GuiBackend::LinuxX11,
        neo.clone(),
        &neo_session.env(),
    );
    drop(neo_session);

    assert_eq!(
        actual, gnu,
        "Neomacs GUI display-variable query cache diverged from attested GNU Emacs 31.1"
    );

    // S2 (#18479): verify the JIT-on path (`NEOVM_JIT_THRESHOLD=1`) compiles
    // the byte-compiled `let` closures and still matches attested GNU 31.1.
    let jit_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-jit-session"))
        .unwrap();
    let mut jit_env = jit_session.env().to_vec();
    jit_env.push(("NEOVM_JIT_THRESHOLD".to_string(), "1".to_string()));
    jit_env.push(("NEOVM_JIT_PROFIT_DEFER".to_string(), "1".to_string()));
    let run_scratch_3 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-display_var_let_cache_gui_oracle-{}",
        "neo-jit"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_3.clone());
    let actual_jit = observe(&root, &run_scratch_3, GuiBackend::LinuxX11, neo, &jit_env);
    drop(jit_session);

    assert_eq!(
        actual_jit, gnu,
        "Neomacs GUI display-variable query cache (JIT-on) diverged from attested GNU Emacs 31.1"
    );
}
