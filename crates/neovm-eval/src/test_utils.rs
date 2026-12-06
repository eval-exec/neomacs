//! Evaluator test support (post-split TEST-SUPPORT-DESIGN.md rev 2).
//!
//! Only fixtures that never construct a `Context` live here: a booted
//! Context belongs to the core boot facade, and tests that need one are
//! re-homed into `neovm-core/core_tests/moved_eval/`. This module is
//! compiled for the crate's own unit tests and, behind `test-support`, for
//! core's test build; the helpers are the single value-level definitions.

pub use neovm_value::test_utils::{
    cargo_workspace_root, init_test_tracing, nextest_workspace_root, workspace_root,
};

/// The one GNU oracle resolver for tests in this crate.
///
/// Re-exported so unit tests write `crate::test_utils::gnu_oracle()` rather
/// than each carrying its own environment/default-path discovery.
pub use neomacs_test_oracle::gnu::{GnuOracle, gnu_oracle};

/// The canonical environment for GNU oracles spawned by in-crate unit tests.
///
/// The two `TempDir`s live for the whole process so the pinned HOME/TMPDIR
/// stay valid.  `bounded_temp_dir` keeps the temp root short enough for any
/// unix socket a probe binds.
struct LegacyCanonicalTestSpawn {
    _home: tempfile::TempDir,
    _tmp: tempfile::TempDir,
    environment: neomacs_test_env::CanonicalEnvironment,
}

fn canonical_test_spawn() -> &'static LegacyCanonicalTestSpawn {
    static SPAWN: std::sync::OnceLock<LegacyCanonicalTestSpawn> = std::sync::OnceLock::new();
    SPAWN.get_or_init(|| {
        let home = neomacs_test_env::bounded_temp_dir("nv-kbd-home-")
            .expect("create canonical unit-test HOME");
        let tmp = neomacs_test_env::bounded_temp_dir("nv-kbd-tmp-")
            .expect("create canonical unit-test TMPDIR");
        let environment = neomacs_test_env::CanonicalEnvironment::new(
            neomacs_test_env::CanonicalProfile::Oracle,
            home.path(),
            tmp.path(),
            workspace_root(),
        )
        .expect("canonical unit-test environment");
        LegacyCanonicalTestSpawn {
            _home: home,
            _tmp: tmp,
            environment,
        }
    })
}

/// A canonically pinned command for a GNU oracle spawned inside a unit test.
///
/// Recorded GNU fixtures were captured under the oracle profile (locale, time
/// zone, login/full name, host, HOME, TMPDIR, umask); a test that spawns GNU
/// itself must give it the same answers or the fixture becomes host-keyed.
pub fn canonical_oracle_command(
    program: impl AsRef<std::ffi::OsStr>,
) -> neomacs_test_env::PinnedCommand {
    canonical_test_spawn().environment.command(program)
}

/// A canonically pinned command for a hermetic child a unit test spawns that
/// is not GNU -- a re-executed test binary, for example.
///
/// The child gets the same Oracle-profile environment as every other
/// harness-spawned process: a test that re-executes itself must not inherit
/// the parent's ambient HOME, TMPDIR, locale or identity, or its result
/// becomes host-keyed.
pub fn canonical_test_command(
    program: impl AsRef<std::ffi::OsStr>,
) -> neomacs_test_env::PinnedCommand {
    canonical_oracle_command(program)
}

/// A canonically pinned command for a GNU probe.
///
/// The campaign's optional process-sandbox wrappers are honored --
/// `NEOVM_LISP_SANDBOX`, then `NEOMACS_PROBE_SANDBOX` -- and the GNU oracle
/// is always the attested reference, run under the canonical oracle
/// environment.  The environment pins do not depend on the wrapper, so a
/// standalone probe, a refresh and a campaign run compare the same values.
pub fn gnu_probe_command() -> neomacs_test_env::PinnedCommand {
    let emacs = gnu_oracle().executable_path();
    // A test already inside a PID sandbox must not nest systemd scopes (the
    // carframe probe's documented constraint); the environment pins still
    // apply to the direct child.
    if std::env::var("CARFRAME_TEST_IN_SANDBOX").as_deref() == Ok("1") {
        return canonical_oracle_command(emacs);
    }
    match probe_sandbox() {
        Some(wrapper) => {
            let mut command = canonical_oracle_command(wrapper);
            command.arg(emacs);
            command
        }
        None => canonical_oracle_command(emacs),
    }
}

/// A canonically pinned GNU command for recording an expectation.
///
/// Recording evaluates Lisp in GNU, so on Linux it must run in a sandbox: an
/// explicit override (`NEOVM_LISP_SANDBOX`, `NEOMACS_PROBE_SANDBOX`,
/// `NEOVM_SANDBOX_RUN`), the tracked `crates/neovm-core/tests/soak/sandbox-run.sh`,
/// or a scratch fallback. A host without a launcher cannot refresh Linux GNU
/// expectations, and saying so beats silently recording them unsandboxed.
pub fn gnu_refresh_command() -> neomacs_test_env::PinnedCommand {
    let emacs = gnu_oracle().executable_path();
    if std::env::var("CARFRAME_TEST_IN_SANDBOX").as_deref() == Ok("1") {
        return canonical_oracle_command(emacs);
    }
    let wrapper = probe_sandbox().unwrap_or_else(|| {
        panic!(
            "refreshing GNU expectations requires a sandbox launcher: \
             expected tracked crates/neovm-core/tests/soak/sandbox-run.sh under {} \
             (or set NEOVM_LISP_SANDBOX / NEOMACS_PROBE_SANDBOX / NEOVM_SANDBOX_RUN)",
            workspace_root().display(),
        )
    });
    let mut command = canonical_oracle_command(wrapper);
    command.arg(emacs);
    command
}

/// A test-owned canonical environment for GNU and hermetic probe children.
///
/// Keep a named owner through command execution, child/worker teardown, and
/// assertions that consume the results. Wrappers borrow this owner instead of
/// returning a command whose HOME/TMPDIR owner has already left scope.
#[must_use = "retain the canonical probe owner through child teardown and assertions"]
pub struct CanonicalTestSpawn {
    _home: neomacs_test_env::TestScratchDir,
    _tmp: neomacs_test_env::TestScratchDir,
    environment: neomacs_test_env::CanonicalEnvironment,
}

impl CanonicalTestSpawn {
    pub fn new(label: &str) -> Self {
        let home = neomacs_test_env::TestScratchDir::bounded(&format!("nv-home-{label}"))
            .expect("create canonical unit-test HOME");
        let tmp = neomacs_test_env::TestScratchDir::bounded(&format!("nv-tmp-{label}"))
            .expect("create canonical unit-test TMPDIR");
        let environment = neomacs_test_env::CanonicalEnvironment::new(
            neomacs_test_env::CanonicalProfile::Oracle,
            home.path(),
            tmp.path(),
            workspace_root(),
        )
        .expect("canonical unit-test environment");
        Self {
            _home: home,
            _tmp: tmp,
            environment,
        }
    }

    /// Native temporary inputs retained by this test's explicit owner.
    pub fn tmpdir(&self) -> &std::path::Path {
        self.environment.tmpdir()
    }

    /// A canonically pinned command for a GNU oracle spawned inside a unit test.
    ///
    /// Recorded GNU fixtures were captured under the oracle profile (locale, time
    /// zone, login/full name, host, HOME, TMPDIR, umask); a test that spawns GNU
    /// itself must give it the same answers or the fixture becomes host-keyed.
    pub fn canonical_oracle_command(
        &self,
        program: impl AsRef<std::ffi::OsStr>,
    ) -> neomacs_test_env::PinnedCommand {
        self.environment.command(program)
    }

    /// A canonically pinned command for a hermetic child a unit test spawns that
    /// is not GNU -- a re-executed test binary, for example.
    ///
    /// The child gets the same Oracle-profile environment as every other
    /// harness-spawned process: a test that re-executes itself must not inherit
    /// the parent's ambient HOME, TMPDIR, locale or identity, or its result
    /// becomes host-keyed.
    pub fn canonical_test_command(
        &self,
        program: impl AsRef<std::ffi::OsStr>,
    ) -> neomacs_test_env::PinnedCommand {
        self.canonical_oracle_command(program)
    }

    /// A canonically pinned command for a GNU probe.
    ///
    /// The campaign's optional process-sandbox wrappers are honored --
    /// `NEOVM_LISP_SANDBOX`, then `NEOMACS_PROBE_SANDBOX` -- and the GNU oracle
    /// is always the attested reference, run under the canonical oracle
    /// environment.  The environment pins do not depend on the wrapper, so a
    /// standalone probe, a refresh and a campaign run compare the same values.
    pub fn gnu_probe_command(&self) -> neomacs_test_env::PinnedCommand {
        let emacs = gnu_oracle().executable_path();
        // A test already inside a PID sandbox must not nest systemd scopes (the
        // carframe probe's documented constraint); the environment pins still
        // apply to the direct child.
        if std::env::var("CARFRAME_TEST_IN_SANDBOX").as_deref() == Ok("1") {
            return self.canonical_oracle_command(emacs);
        }
        match probe_sandbox() {
            Some(wrapper) => {
                let mut command = self.canonical_oracle_command(wrapper);
                command.arg(emacs);
                command
            }
            None => self.canonical_oracle_command(emacs),
        }
    }

    /// A canonically pinned GNU command for recording an expectation.
    ///
    /// Recording evaluates Lisp in GNU, so on Linux it must run in a sandbox: an
    /// explicit override (`NEOVM_LISP_SANDBOX`, `NEOMACS_PROBE_SANDBOX`,
    /// `NEOVM_SANDBOX_RUN`), the tracked `crates/neovm-core/tests/soak/sandbox-run.sh`,
    /// or a scratch fallback. A host without a launcher cannot refresh Linux GNU
    /// expectations, and saying so beats silently recording them unsandboxed.
    pub fn gnu_refresh_command(&self) -> neomacs_test_env::PinnedCommand {
        let emacs = gnu_oracle().executable_path();
        if std::env::var("CARFRAME_TEST_IN_SANDBOX").as_deref() == Ok("1") {
            return self.canonical_oracle_command(emacs);
        }
        let wrapper = probe_sandbox().unwrap_or_else(|| {
            panic!(
                "refreshing GNU expectations requires a sandbox launcher: \
             expected tracked crates/neovm-core/tests/soak/sandbox-run.sh under {} \
             (or set NEOVM_LISP_SANDBOX / NEOMACS_PROBE_SANDBOX / NEOVM_SANDBOX_RUN)",
                workspace_root().display(),
            )
        });
        let mut command = self.canonical_oracle_command(wrapper);
        command.arg(emacs);
        command
    }
}

/// The process sandbox wrapper, when one is configured or installed.
///
/// Explicit environment overrides win first; otherwise on Linux the tracked
/// `crates/neovm-core/tests/soak/sandbox-run.sh` in the workspace is preferred
/// ahead of any gitignored scratch fallback so clean checkouts and CI runners
/// work out of the box.
fn probe_sandbox() -> Option<std::ffi::OsString> {
    std::env::var_os("NEOVM_LISP_SANDBOX")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("NEOMACS_PROBE_SANDBOX").filter(|v| !v.is_empty()))
        .or_else(|| std::env::var_os("NEOVM_SANDBOX_RUN").filter(|v| !v.is_empty()))
        .or_else(|| {
            // The sandbox wrapper is a Linux process launcher (`systemd-run` /
            // PID namespaces); a Darwin host runs the local GNU reference
            // directly.
            if !cfg!(target_os = "linux") {
                return None;
            }
            let root = workspace_root();
            let tracked = root.join("crates/neovm-core/tests/soak/sandbox-run.sh");
            if tracked.is_file() {
                return Some(tracked.into_os_string());
            }
            root.ancestors()
                .map(|ancestor| ancestor.join("tmp/v10x/sandbox-run.sh"))
                .find(|path| path.is_file())
                .map(std::path::PathBuf::into_os_string)
        })
}

/// The checked-in canonical production registration plan (generated by
/// `cargo xtask canonical-subr-plan`), beside the H3 snapshots.
const CANONICAL_SUBR_NAMES: &str = include_str!("canonical_subr_names.tsv");
const CANONICAL_SUBR_STEP_PLAN: &str = include_str!("canonical_subr_step_plan.tsv");

pub(crate) struct CanonicalPlanName {
    pub(crate) name: &'static str,
    pub(crate) min: u16,
    pub(crate) max: Option<u16>,
    pub(crate) layer: &'static str,
    pub(crate) cfg: &'static str,
}

pub(crate) struct CanonicalPlanStep {
    pub(crate) kind: &'static str,
    pub(crate) id: &'static str,
    pub(crate) layer: &'static str,
    pub(crate) first: usize,
    pub(crate) count: usize,
    pub(crate) marker: &'static str,
}

fn canonical_plan_names() -> Vec<CanonicalPlanName> {
    CANONICAL_SUBR_NAMES
        .lines()
        .skip(1)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split('\t');
            let name = fields.next().expect("canonical plan name");
            let min = fields
                .next()
                .expect("canonical plan min")
                .parse()
                .expect("canonical plan min");
            let max = match fields.next().expect("canonical plan max") {
                "-" => None,
                max => Some(max.parse().expect("canonical plan max")),
            };
            let layer = fields.next().expect("canonical plan layer");
            let cfg = fields.next().expect("canonical plan cfg");
            assert!(fields.next().is_none(), "extra name field: {line}");
            CanonicalPlanName {
                name,
                min,
                max,
                layer,
                cfg,
            }
        })
        .collect()
}

fn canonical_plan_steps() -> Vec<CanonicalPlanStep> {
    CANONICAL_SUBR_STEP_PLAN
        .lines()
        .skip(1)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split('\t');
            let _step = fields.next().expect("canonical step");
            let kind = fields.next().expect("canonical step kind");
            let id = fields.next().expect("canonical step id");
            let layer = fields.next().expect("canonical step layer");
            let first: usize = fields
                .next()
                .expect("canonical step first")
                .parse()
                .expect("canonical step first");
            let count: usize = fields
                .next()
                .expect("canonical step count")
                .parse()
                .expect("canonical step count");
            let marker = fields.next().expect("canonical step marker");
            assert!(fields.next().is_none(), "extra step field: {line}");
            CanonicalPlanStep {
                kind,
                id,
                layer,
                first,
                count,
                marker,
            }
        })
        .collect()
}

/// The eval-owned registrar steps of the canonical plan, in production order.
///
/// The unit-runtime walks match this enum exhaustively, and the plan test
/// checks the enum's ids against the checked-in plan, so a new eval step
/// cannot be added on one side only. Public (test-support only) so the
/// display unit-runtime walk reuses the same typed eval-step vocabulary
/// instead of matching plan id strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CanonicalEvalStep {
    Lcms,
    Data,
    Ordinary,
    Fboundp,
    FileNotify,
    EventProperties,
    Public,
}

impl CanonicalEvalStep {
    pub const ALL: [Self; 7] = [
        Self::Lcms,
        Self::Data,
        Self::Ordinary,
        Self::Fboundp,
        Self::FileNotify,
        Self::EventProperties,
        Self::Public,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Lcms => "eval.lcms",
            Self::Data => "eval.data",
            Self::Ordinary => "eval.ordinary",
            Self::Fboundp => "eval.fboundp",
            Self::FileNotify => "eval.file_notify",
            Self::EventProperties => "eval.event_properties",
            Self::Public => "eval.public",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "eval.lcms" => Self::Lcms,
            "eval.data" => Self::Data,
            "eval.ordinary" => Self::Ordinary,
            "eval.fboundp" => Self::Fboundp,
            "eval.file_notify" => Self::FileNotify,
            "eval.event_properties" => Self::EventProperties,
            "eval.public" => Self::Public,
            _ => return None,
        })
    }
}

/// The one T6 reference sequence: the plan's host-active rows plus the event
/// marker, typed exactly as the registration trace records them.
///
/// Pure read over the checked-in plan through the shared `HostCfgClass`
/// predicate; no state and no runtime construction. Core's production trace,
/// eval's unit-runtime trace and display's unit-runtime trace are each
/// compared with this one sequence.
pub fn canonical_host_active_trace_for_test() -> Vec<crate::emacs_core::subr::SubrRegistration> {
    let names = canonical_plan_names();
    let mut trace = Vec::new();
    for step in canonical_plan_steps() {
        if step.kind == "eval_call" {
            match CanonicalEvalStep::from_id(step.id)
                .unwrap_or_else(|| panic!("unknown canonical eval step {:?}", step.id))
            {
                CanonicalEvalStep::EventProperties => {
                    trace.push(crate::emacs_core::subr::SubrRegistration::EventSymbolProperties);
                    continue;
                }
                CanonicalEvalStep::Lcms
                | CanonicalEvalStep::Data
                | CanonicalEvalStep::Ordinary
                | CanonicalEvalStep::Fboundp
                | CanonicalEvalStep::FileNotify
                | CanonicalEvalStep::Public => {}
            }
        }
        for row in &names[step.first - 1..step.first - 1 + step.count] {
            let class = crate::host_cfg::HostCfgClass::from_label(row.cfg)
                .unwrap_or_else(|| panic!("unknown plan cfg label {:?}", row.cfg));
            if class.is_active() {
                trace.push(crate::emacs_core::subr::SubrRegistration::Subr {
                    name: row.name,
                    min: row.min,
                    max: row.max,
                });
            }
        }
    }
    trace
}

/// The evaluator's cfg(test) unit runtime (H5a/T5).
///
/// One set per crate: eval and the layers below it are REAL; every upper
/// layer slot is either an ABSENT-LAYER refusal (PANIC), a recorded
/// absent-by-construction no-op, or a structural ASSERT-EMPTY check. The
/// sqlite, dbus, and timefns carried slots are empty markers: this runtime
/// cannot see those system thread-locals. The proof is minted only by the
/// one production publication entry,
/// [`hooks_proof::install_eval_hooks`], after the full set is installed.
#[cfg(test)]
mod unit_runtime {
    #![allow(unexpected_cfgs)]

    use crate::emacs_core::eval::Context;
    use crate::emacs_core::eval::buffer_kill::BufferKillHooks;
    use crate::emacs_core::eval::call_interactively::CallInteractivelyHooks;
    use crate::emacs_core::eval::case_tables::CaseTableHooks;
    use crate::emacs_core::eval::display_query_hooks::DisplayQueryHooks;
    use crate::emacs_core::eval::hooks_proof::{
        DisplayServiceHooks, EvalHookSet, EvalHooksInstalled, FileNotifyHostQueries,
        FrontendServiceHooks, TimerServiceHooks, WaitServiceHooks, install_eval_hooks,
    };
    use crate::emacs_core::eval::input_hooks::{InputHooks, SignalWakeSource};
    use crate::emacs_core::eval::kmacro_hooks::KmacroHooks;
    use crate::emacs_core::eval::lifecycle::{
        BootHooks, CommandSeamHooks, DbusbindHooks, DynamicModuleHooks, FileIoHooks, FontsetHooks,
        LifecycleHooks, TerminalHooks, WindowTreeHooks, WorldStateHooks, XfacesHooks,
    };
    use crate::emacs_core::eval::perf::PerfHooks;
    use crate::emacs_core::eval::process_hooks::ProcessHooks;
    use neovm_value::error::EvalResult;
    use neovm_value::value::Value;
    use std::sync::OnceLock;

    crate::eval_absent_layer_slots!();
    use absent_layer_slots as s;

    /// Exact premise-asserting terminal live-ids slot for the eval unit
    /// runtime.
    ///
    /// The runtime has no native terminal and every terminal-creating path is
    /// an absent hook, so zero live terminals is the exact answer — GNU's
    /// keyboard.c:8113-8124 last-terminal test (`!terminal_list->next_terminal`)
    /// also takes the fatal path at zero. The eval-side Lisp registry is real:
    /// Context construction installs this runtime's per-thread empty handle
    /// (`terminal_current_registry_handle`) and `ensure_terminal` would
    /// populate it. Assert the registry is still empty; a terminal record
    /// here means the fold is not exact and the test must run in core.
    fn unit_terminal_live_ids() -> Vec<u64> {
        let handle = s::terminal_current_registry_handle();
        let has_records = !handle.borrow().terminals.is_empty();
        assert!(
            !has_records,
            "ABSENT layer: the eval unit runtime has a terminal record; run this test in core"
        );
        Vec::new()
    }

    /// Exact premise-asserting no-op delete for the eval unit runtime.
    ///
    /// GNU `delete_terminal` with no matching record is an empty fold; assert
    /// the requested id has no terminal record in this runtime's registry,
    /// then answer nil. The native delete slot stays display-owned in
    /// production.
    fn unit_terminal_delete_noelisp(
        ctx: &mut crate::emacs_core::eval::Context,
        terminal_id: u64,
    ) -> neovm_value::error::EvalResult {
        let present = ctx
            .terminal_registry
            .borrow()
            .terminals
            .contains_key(&terminal_id);
        assert!(
            !present,
            "ABSENT layer: the eval unit runtime has terminal record {terminal_id}; run this test in core"
        );
        Ok(Value::NIL)
    }

    /// The two exact terminal slots must REFUSE the fold the moment a terminal
    /// Lisp record exists in the unit runtime: the empty answer is exact only
    /// while the runtime's registry is empty (GNU keyboard.c:8113-8124 and
    /// terminal.c delete_terminal). This proves the ABSENT panic rather than a
    /// silent wrong answer.
    #[test]
    fn unit_terminal_slots_refuse_when_a_terminal_record_exists() {
        let mut context = Context::new(unit_runtime());
        context.terminal_registry.borrow_mut().ensure_terminal(7);
        let live =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unit_terminal_live_ids()));
        let payload = live.expect_err("a terminal record must refuse the live-ids fold");
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("");
        assert!(
            message.contains("ABSENT layer"),
            "unexpected live-ids panic message: {message}"
        );
        let delete = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unit_terminal_delete_noelisp(&mut context, 7)
        }));
        let payload = delete.expect_err("a terminal record must refuse the delete fold");
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("");
        assert!(
            message.contains("ABSENT layer"),
            "unexpected delete panic message: {message}"
        );
    }

    include!("upper_subrs.generated.rs");

    // The upper layers' bootstrap variables, generated from the four
    // canonical production binders (fileio, process, dbusbind, xfaces). T4:
    // Lisp_Object variables get their uninterned ABSENT-LAYER marker (so
    // boundp/specialness match production while a use fails loudly); typed
    // forwarded slots get the binder's own production default, because a
    // typed slot refuses the marker. The core-side snapshot equality test is
    // the P2 gate.
    include!("upper_bootstrap_vars.generated.rs");

    fn boot_register_core_bootstrap_vars(obarray: &mut neovm_value::symbol::Obarray) {
        s::bind_absent_bootstrap_vars(obarray, UPPER_BOOTSTRAP_VARS);
    }

    /// The production arm is core's real platform hook; the eval unit harness
    /// does not need the w32 symbol block, so this slot is a no-op here.
    fn boot_register_platform_bootstrap_vars(_obarray: &mut neovm_value::symbol::Obarray) {}

    /// The unit runtime's startup-frame seed. Eval cannot name the display
    /// module and this runtime holds no frame record, so seeding is an
    /// exact no-op: the premise below refuses the fold the moment a frame
    /// ever exists here, and the returned id has no semantic consumer
    /// (two call sites discard it and the third only prints it in a
    /// bootstrap trace, load/mod.rs:6414; the frame manager stays empty),
    /// so GNU's `buffer_window_count == 0' branch of
    /// `force-mode-line-update' follows by construction (buffer.c:1540-1545).
    fn boot_seed_batch_startup_frame(ctx: &mut Context) -> neovm_value::display_vocab::FrameId {
        assert!(
            ctx.frame_manager().frames.is_empty(),
            "ABSENT layer: the eval unit runtime cannot seed a startup frame over existing frames; run this test in core"
        );
        neovm_value::display_vocab::FrameId(0)
    }

    /// Walk the canonical production registration plan. Eval-owned steps call
    /// the same registrars production calls; the event step runs the same
    /// production initialization through the same wrapper core uses; upper
    /// and display segments register the plan's host-active names in plan
    /// order with the H3 panicking entrypoints. The resulting trace is the
    /// eval half of the T6 literal-equality gate.
    fn register_core_subrs(ctx: &mut Context) {
        let names = super::canonical_plan_names();
        let mut upper: std::collections::BTreeMap<
            &'static str,
            (u16, Option<u16>, fn(&mut Context, Vec<Value>) -> EvalResult),
        > = UPPER_SUBRS
            .iter()
            .map(|&(name, min, max, function)| (name, (min, max, function)))
            .collect();
        for step in super::canonical_plan_steps() {
            match step.kind {
                "eval_call" => {
                    let eval_step = super::CanonicalEvalStep::from_id(step.id)
                        .unwrap_or_else(|| panic!("unknown canonical eval step {:?}", step.id));
                    match eval_step {
                        super::CanonicalEvalStep::Lcms => {
                            crate::emacs_core::builtins::lcms::register_subrs(ctx)
                        }
                        super::CanonicalEvalStep::Data => {
                            crate::emacs_core::data::register_subrs(ctx)
                        }
                        super::CanonicalEvalStep::Ordinary => {
                            crate::emacs_core::eval::register_subrs(ctx)
                        }
                        super::CanonicalEvalStep::Fboundp => {
                            ctx.register_subr(crate::emacs_core::eval::FBOUNDP_SUBR)
                        }
                        super::CanonicalEvalStep::FileNotify => {
                            std::cfg_select! {
                                any(target_os = "linux", target_os = "macos", target_os = "windows") => {
                                    crate::emacs_core::builtins::file_notify::register_subrs(ctx);
                                }
                                _ => {}
                            }
                        }
                        super::CanonicalEvalStep::EventProperties => {
                            // SAFETY: same contract as core's production
                            // compatibility step: the effect is the audited
                            // data-only event-symbol property initialization;
                            // it does not call Lisp or mutate canonical
                            // function/debugger metadata.
                            unsafe {
                                ctx.obarray_view_mut().with_legacy_value_write(
                                    crate::emacs_core::builtins::symbols::init_event_symbol_properties,
                                );
                            }
                        }
                        super::CanonicalEvalStep::Public => {
                            crate::emacs_core::eval::register_public_subrs(ctx)
                        }
                    }
                }
                "display_segment" | "upper_segment" => {
                    for row in &names[step.first - 1..step.first - 1 + step.count] {
                        assert_eq!(
                            row.layer, step.layer,
                            "step {}: row {} layer",
                            step.id, row.name
                        );
                        let class = crate::host_cfg::HostCfgClass::from_label(row.cfg)
                            .unwrap_or_else(|| panic!("unknown plan cfg label {:?}", row.cfg));
                        if !class.is_active() {
                            // Eval-owned feature classes are compiled in every
                            // build. Activity still decides registration.
                            if class.standin_ignores_feature_cfg() {
                                upper.remove(row.name);
                            }
                            continue;
                        }
                        let (upper_min, upper_max, function) =
                            upper.remove(row.name).unwrap_or_else(|| {
                                panic!("plan row {:?} has no compiled panicking entry", row.name)
                            });
                        assert_eq!(
                            (row.min, row.max),
                            (upper_min, upper_max),
                            "{}: plan arity",
                            row.name
                        );
                        if let Some(spec) = buffer_family_subr(row.name)
                            .or_else(|| arithmetic_family_subr(row.name))
                            .or_else(|| symbols_family_subr(row.name))
                            .or_else(|| strings_family_subr(row.name))
                            .or_else(|| misc_family_subr(row.name))
                            .or_else(|| editfns_family_subr(row.name))
                            .or_else(|| propertize_family_subr(row.name))
                        {
                            let arity = spec.arity();
                            assert_eq!(
                                (arity.min(), arity.max()),
                                (upper_min, upper_max),
                                "{}: bound subr arity",
                                row.name
                            );
                            ctx.register_subr(spec);
                            continue;
                        }
                        ctx.register_subr(crate::emacs_core::subr::SubrSpec::new(
                            row.name,
                            crate::emacs_core::subr::NativeFn::ContextVec(function),
                            crate::emacs_core::subr::SubrArity::new(upper_min, upper_max),
                        ));
                    }
                }
                other => panic!("unknown canonical step kind {other:?}"),
            }
        }
        assert!(
            upper.is_empty(),
            "compiled upper entry not covered by the plan: {:?}",
            upper.keys().next()
        );
    }

    #[cfg(debug_assertions)]
    const DYNAMIC_MODULE_FINGERPRINT: Option<fn(&mut u64)> = Some(s::dynamic_module_fingerprint);
    #[cfg(not(debug_assertions))]
    const DYNAMIC_MODULE_FINGERPRINT: Option<fn(&mut u64)> = None;

    static LIFECYCLE: LifecycleHooks = LifecycleHooks::new(
        DynamicModuleHooks::new(
            s::dynamic_module_reset,
            DYNAMIC_MODULE_FINGERPRINT,
            s::dynamic_module_load_module,
            s::dynamic_module_apply_module_function,
            s::dynamic_module_module_call_active,
            s::dynamic_module_collect_gc_roots,
        ),
        WorldStateHooks::new(
            s::sqlite_world_state_placeholder,
            s::sqlite_world_state_swap,
        ),
        DbusbindHooks::new(
            WorldStateHooks::new(
                s::dbusbind_world_state_placeholder,
                s::dbusbind_world_state_swap,
            ),
            s::dbusbind_drain_events,
            s::dbusbind_has_active_watches,
            s::dbusbind_reset_thread_locals,
        ),
        WorldStateHooks::new(
            s::timefns_world_state_placeholder,
            s::timefns_world_state_swap,
        ),
        BootHooks::new(
            s::boot_ensure_startup_compat_variables,
            s::boot_clear_created_lisp_face,
            s::boot_remove_face_new_frame_defaults_entry,
            s::boot_restore_created_faces_from_table,
            s::boot_gui_window_system_symbol,
            s::boot_apply_post_image_init,
            s::boot_apply_lread_constants,
            s::boot_install_host_environment_snapshot,
            s::boot_shell_file_name_install,
            s::boot_shell_file_name_install_dump_default,
            boot_seed_batch_startup_frame,
            boot_register_core_bootstrap_vars,
            boot_register_platform_bootstrap_vars,
            s::boot_init_frame_lisp_faces,
            s::boot_prepare_runtime_faces,
            s::boot_sync_runtime_face_table,
            s::boot_ensure_lisp_face_id_property,
            s::boot_clear_font_cache_state,
        ),
        FileIoHooks::new(
            s::fileio_expand_file_name_entry,
            s::fileio_dispatch_file_handler,
            s::fileio_lock_file,
            s::fileio_unlock_file,
            s::fileio_unlink_file_path,
        ),
        TerminalHooks::new(
            s::terminal_handle_value,
            unit_terminal_delete_noelisp,
            s::terminal_frame_terminal,
            s::terminal_suspend_emacs,
            s::terminal_print_handle,
            s::terminal_configure_window_system_runtime,
            s::terminal_park_carrier_tls,
            Some(s::terminal_carrier_tls_fingerprint),
            s::terminal_reset_thread_locals,
            s::terminal_reset_handle,
            s::terminal_world_state_placeholder,
            s::terminal_swap_world_state,
            unit_terminal_live_ids,
            s::terminal_current_registry_handle,
            s::terminal_install_registry_handle,
            s::terminal_install_owner_registry_handle,
            Some(s::terminal_detach_registry),
            s::terminal_open_tty_main_job,
        ),
        FontsetHooks::new(
            s::fontset_alias_alist_startup_value,
            s::fontset_list_value,
            s::fontset_reset,
            s::fontset_snapshot,
            s::fontset_restore,
        ),
        CommandSeamHooks::new(
            s::command_window_configuration_capture,
            s::command_window_configuration_restore,
            s::command_run_redisplay_window_change_hooks,
            s::command_unwind_minibuffer_session,
            s::command_unwind_minibuffer_buffer,
            s::command_get_char_property,
            // The real completion seam trio, not stand-ins: these are the
            // same functions core publishes (`minibuffer::*` re-exports them)
            // and production registers as `try-completion`,
            // `all-completions`, and `test-completion`.
            crate::emacs_core::eval::data::minibuffer_entry::builtin_try_completion,
            crate::emacs_core::eval::data::minibuffer_entry::builtin_all_completions,
            // The real completion seam, not a stand-in: this is the same
            // function core publishes (`minibuffer::builtin_test_completion`
            // re-exports it) and production registers as `test-completion`.
            crate::emacs_core::eval::data::minibuffer_entry::builtin_test_completion,
            s::command_menu_bar_top_level_items,
            s::command_key_binding,
            s::command_where_is_internal,
        ),
        WindowTreeHooks::new(
            s::window_tree_window_resize_check,
            s::window_tree_apply_mini_window_resize,
            s::window_tree_frame_resize_pixelwise,
            s::window_tree_frame_parameter_entry,
        ),
        XfacesHooks::new(
            s::xfaces_park_carrier_tls,
            Some(s::xfaces_carrier_tls_fingerprint),
            s::xfaces_current_registry_handle,
            s::xfaces_install_registry_handle,
            Some(s::xfaces_detach_registry),
        ),
        s::timefns_reset,
        s::sqlite_reset,
    );

    /// Documented no-op process shutdown for the eval unit runtime.
    ///
    /// Process creation is a system-layer primitive, so a well-formed unit
    /// runtime has an empty live process table and GNU's `shut_down_emacs`
    /// "shut down every process" fold is exact. The premise is asserted: if a
    /// test ever seats a live process here, the no-op would silently skip
    /// real teardown, so it refuses instead. Production installs the real
    /// system body.
    fn unit_process_shutdown_noop(ctx: &mut Context) -> Result<(), neovm_value::error::Flow> {
        let live = ctx.processes().live_process_ids();
        assert!(
            live.is_empty(),
            "ABSENT layer: unit process table is not empty ({live:?}); run this test in core"
        );
        Ok(())
    }

    static PROCESS: ProcessHooks = ProcessHooks::new(
        unit_process_shutdown_noop,
        s::process_open_channel,
        s::process_print_handle,
        s::process_wait_notifier,
        s::process_terminate_and_defer_reaping,
    );

    /// GNU's `pending_signals` (src/keyboard.c:105), read exactly as the
    /// production slot reads it: one load of the evaluator's
    /// `ASYNC_ATTENTION` word's `OsSignal` bit (system `os_signal::pending`).
    ///
    /// The eval unit runtime installs no OS-signal source (`unit_harness`
    /// never runs core's `os_signal::install`), so in product use the bit
    /// stays clear and the answer is false. A test that raises the bit is
    /// controlling the same word production reads, NOT a different predicate:
    /// the slot must never answer differently from production for the same
    /// state (peer 5786). What to do with the raised bit is the drain's job,
    /// exactly as on the production path.
    fn unit_os_signal_pending() -> bool {
        crate::emacs_core::eval::ASYNC_ATTENTION
            .is_raised(crate::emacs_core::eval::AsyncSource::OsSignal)
    }

    /// The exact empty fold of GNU's `process_pending_signals`
    /// (`os_signal::drain_pending_os_signals`), for a runtime with no signal
    /// source:
    ///
    /// 1. clear the pending flag first -- production's first statement takes
    ///    the same `ASYNC_ATTENTION` bit, so a delivery cannot make every
    ///    later safe point take the cold path;
    /// 2. consume a captured termination signal -- structurally absent here
    ///    (`input_take_termination_signal` is ASSERT-EMPTY `None`);
    /// 3. walk the per-signal `PENDING` slots -- no handler exists to fill
    ///    them, so the fold has nothing to deliver.
    ///
    /// Nothing else is skipped: the unit runtime has no source that could
    /// produce a delivery, so the fold is exact rather than a stub.
    fn unit_take_termination_signal() -> Option<i32> {
        crate::emacs_core::eval::ASYNC_ATTENTION
            .take(crate::emacs_core::eval::AsyncSource::TerminationSignal);
        s::input_take_termination_signal()
    }

    type UnitOsSignalPollHook =
        fn(neovm_value::quit::LeafOsSignalContext<'_>) -> neovm_value::quit::LeafOsSignalPoll;
    type UnitDrainOsSignalsHook = fn(&mut Context) -> Result<(), neovm_value::error::Flow>;

    thread_local! {
        static UNIT_OS_SIGNAL_POLL_HOOK: std::cell::Cell<Option<UnitOsSignalPollHook>> =
            const { std::cell::Cell::new(None) };
        static UNIT_DRAIN_OS_SIGNALS_HOOK: std::cell::Cell<Option<UnitDrainOsSignalsHook>> =
            const { std::cell::Cell::new(None) };
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn with_unit_os_signal_hooks<R>(
        poll_hook: UnitOsSignalPollHook,
        drain_hook: UnitDrainOsSignalsHook,
        body: impl FnOnce() -> R,
    ) -> R {
        let prev_poll = UNIT_OS_SIGNAL_POLL_HOOK.with(|slot| slot.replace(Some(poll_hook)));
        let prev_drain = UNIT_DRAIN_OS_SIGNALS_HOOK.with(|slot| slot.replace(Some(drain_hook)));
        struct Guard(Option<UnitOsSignalPollHook>, Option<UnitDrainOsSignalsHook>);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = UNIT_OS_SIGNAL_POLL_HOOK.try_with(|slot| slot.set(self.0.take()));
                let _ = UNIT_DRAIN_OS_SIGNALS_HOOK.try_with(|slot| slot.set(self.1.take()));
            }
        }
        let _guard = Guard(prev_poll, prev_drain);
        body()
    }

    fn unit_drain_pending_os_signals(ctx: &mut Context) -> Result<(), neovm_value::error::Flow> {
        if let Some(hook) = UNIT_DRAIN_OS_SIGNALS_HOOK
            .try_with(|slot| slot.get())
            .ok()
            .flatten()
        {
            return hook(ctx);
        }
        crate::emacs_core::eval::ASYNC_ATTENTION
            .take(crate::emacs_core::eval::AsyncSource::OsSignal);
        Ok(())
    }

    fn unit_poll_os_signal_for_leaf(
        ctx: neovm_value::quit::LeafOsSignalContext<'_>,
    ) -> neovm_value::quit::LeafOsSignalPoll {
        if let Some(hook) = UNIT_OS_SIGNAL_POLL_HOOK
            .try_with(|slot| slot.get())
            .ok()
            .flatten()
        {
            return hook(ctx);
        }
        crate::emacs_core::eval::ASYNC_ATTENTION
            .take(crate::emacs_core::eval::AsyncSource::TerminationSignal);
        crate::emacs_core::eval::ASYNC_ATTENTION
            .take(crate::emacs_core::eval::AsyncSource::OsSignal);
        neovm_value::quit::LeafOsSignalPoll::Continue
    }

    type UnitTtyEscapeHook = fn(&mut Context) -> bool;

    thread_local! {
        static UNIT_TTY_ESCAPE_HOOK: std::cell::Cell<Option<UnitTtyEscapeHook>> =
            const { std::cell::Cell::new(None) };
    }

    /// Install a thread-local test hook for `try_controlling_tty_emergency_escape`
    /// under `unit_runtime()` (#18052 SF3 / r10). Restored automatically on drop.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn with_unit_tty_emergency_escape_hook<R>(
        hook: fn(&mut Context) -> bool,
        body: impl FnOnce() -> R,
    ) -> R {
        let prev = UNIT_TTY_ESCAPE_HOOK.with(|slot| slot.replace(Some(hook)));
        struct Guard(Option<fn(&mut Context) -> bool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = UNIT_TTY_ESCAPE_HOOK.try_with(|slot| slot.set(self.0.take()));
            }
        }
        let _guard = Guard(prev);
        body()
    }

    fn unit_has_controlling_tty_emergency_escape() -> bool {
        UNIT_TTY_ESCAPE_HOOK
            .try_with(|slot| slot.get().is_some())
            .unwrap_or(false)
    }

    fn unit_try_controlling_tty_emergency_escape(ctx: &mut Context) -> bool {
        let hook = UNIT_TTY_ESCAPE_HOOK
            .try_with(|slot| slot.get())
            .ok()
            .flatten();
        hook.is_some_and(|f| f(ctx))
    }

    fn unit_write_fatal_abort_diagnostic() {}

    fn unit_terminate_with_abort(_print_backtrace: bool) -> ! {
        std::process::abort()
    }

    static INPUT: InputHooks = InputHooks::new(
        s::input_interrupt_for_input_event_if_requested,
        unit_os_signal_pending,
        unit_take_termination_signal,
        unit_drain_pending_os_signals,
        unit_poll_os_signal_for_leaf,
        SignalWakeSource::SelfPipe {
            read_fd: s::input_signal_wake_pipe_read_fd,
            drain: s::input_drain_signal_wake_pipe,
        },
        unit_has_controlling_tty_emergency_escape,
        unit_try_controlling_tty_emergency_escape,
        unit_write_fatal_abort_diagnostic,
        unit_terminate_with_abort,
    );

    static CALL_INTERACTIVELY: CallInteractivelyHooks =
        CallInteractivelyHooks::new(s::call_interactively_resolve);

    static CASE_TABLES: CaseTableHooks = CaseTableHooks::new(
        crate::emacs_core::eval::case_table_adapter::current_case_canon_table,
        crate::emacs_core::eval::case_table_adapter::current_case_upcase_table,
        crate::emacs_core::eval::case_table_adapter::sync_current_buffer_case_table_state,
        crate::emacs_core::eval::case_table_adapter::standard_case_table_for_admission,
        crate::emacs_core::eval::case_table_adapter::case_table_override_for_current_buffer,
    );

    static BUFFER_KILL: BufferKillHooks = BufferKillHooks::new(s::buffer_kill_before);

    /// Documented no-op auto-save body for the eval unit runtime.
    ///
    /// The no-op is exact only while the runtime has no auto-save candidate
    /// buffer: a buffer whose `buffer-auto-save-file-name` is a string and
    /// which was modified since its last auto-save. The unit runtime CAN make
    /// such a buffer, and GNU would then call the system auto-save body, so
    /// the premise is asserted rather than silently folded. The counter is
    /// test-only evidence that the shutdown and command-loop seams actually
    /// reach this slot.
    static AUTO_SAVE_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// True when any live buffer meets GNU's auto-save candidate test
    /// (`STRINGP (auto_save_file_name)` and modified since the last
    /// auto-save; indirect buffers are skipped by `Fdo_auto_save`).
    fn auto_save_candidate_exists(ctx: &Context) -> bool {
        ctx.edit.buffers.buffer_list().into_iter().any(|id| {
            let Some(buffer) = ctx.edit.buffers.get(id) else {
                return false;
            };
            buffer.auto_save_file_name_value().is_string()
                && buffer.base_buffer().is_none()
                && buffer.autosave_modified_tick() < buffer.modified_tick()
        })
    }

    fn unit_auto_save_noop(ctx: &mut Context, _no_message: Value, _current: Value) -> EvalResult {
        if auto_save_candidate_exists(ctx) {
            panic!(
                "ABSENT layer: do-auto-save has a candidate buffer in the eval unit runtime; run this test in core"
            );
        }
        AUTO_SAVE_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Value::NIL)
    }

    /// Number of times the unit auto-save slot was entered (test evidence).
    pub(crate) fn auto_save_slot_calls_for_test() -> usize {
        AUTO_SAVE_CALLS.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Reset the unit auto-save slot counter before a seam assertion.
    pub(crate) fn reset_auto_save_slot_calls_for_test() {
        AUTO_SAVE_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
    }

    static AUTO_SAVE: crate::emacs_core::eval::auto_save_hooks::AutoSaveHooks =
        crate::emacs_core::eval::auto_save_hooks::AutoSaveHooks::new(unit_auto_save_noop);

    /// A buffer the unit runtime made file-visiting and modified must refuse
    /// the "empty fold" no-op: its premise (no auto-save candidate) is false,
    /// so GNU would have called the system body. The test proves the ABSENT
    /// panic rather than a silent nil.
    #[test]
    fn unit_auto_save_slot_refuses_a_candidate_buffer() {
        let mut context = Context::new(unit_runtime());
        context
            .eval_str("(setq unit-auto-save-b (get-buffer-create \"unit-auto-save-candidate\"))")
            .expect("candidate buffer");
        let buffer = context
            .eval_str("unit-auto-save-b")
            .expect("candidate buffer value");
        let id = buffer.as_buffer_id().expect("candidate buffer object");
        context
            .edit
            .buffers
            .get_mut(id)
            .expect("candidate buffer live")
            .set_auto_save_file_name_value(Value::string("unit-auto-save-candidate.auto"));
        context
            .eval_str("(save-current-buffer (set-buffer unit-auto-save-b) (insert \"x\"))")
            .expect("candidate buffer mutation");
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unit_auto_save_noop(&mut context, Value::T, Value::NIL)
        }));
        let payload = outcome.expect_err("a candidate buffer must refuse the unit no-op");
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("");
        assert!(
            message.contains("ABSENT layer"),
            "unexpected panic message: {message}"
        );
    }

    static KMACRO: KmacroHooks = KmacroHooks::new(
        s::kmacro_start,
        s::kmacro_end,
        s::kmacro_call_last,
        s::kmacro_execute,
        s::kmacro_store_event,
    );

    static DISPLAY_WINDOW: crate::emacs_core::eval::display_query_hooks::DisplayWindowHooks =
        crate::emacs_core::eval::display_query_hooks::DisplayWindowHooks::new(
            s::display_window_ensure_selected_frame_id,
            s::display_window_remember_selected_window_point,
            s::display_window_window_body_dimensions,
            s::display_window_resize_mini_window,
            s::display_window_update_auto_hscroll,
            s::display_window_fontset_generation,
            s::display_window_window_domain_frame_of,
            s::display_window_window_regions_at,
            s::display_window_motion_resolve,
            s::display_window_window_line_wrap,
            s::display_window_window_body_width,
            s::display_window_window_hscroll,
            s::display_window_invisible_status,
            s::display_window_invisible_source_run_end,
            s::display_window_composition_font_or_frame_at,
            s::display_window_font_object_from_opened,
        );

    static DISPLAY_QUERY: DisplayQueryHooks = DisplayQueryHooks::new(
        s::display_query_redisplay_idle_skip,
        s::display_query_mode_line_flow,
        s::display_query_face_realization,
        s::display_query_frame_tty_target,
        DISPLAY_WINDOW,
    );

    #[cfg(debug_assertions)]
    const PERF_CARRIER_FINGERPRINT: Option<fn(&mut u64)> = Some(s::perf_fingerprint);
    #[cfg(not(debug_assertions))]
    const PERF_CARRIER_FINGERPRINT: Option<fn(&mut u64)> = None;

    static PERF: PerfHooks =
        PerfHooks::new(s::perf_record, s::perf_reset, PERF_CARRIER_FINGERPRINT);

    /// The eval unit runtime's deadline wait: one Green select slice; with no
    /// Green seat, block the OS thread to the shared timer deadline. There is
    /// no process-output backend below eval to service here.
    fn unit_wait_for_duration_until_timer_deadline(
        ctx: &mut Context,
        duration: std::time::Duration,
        timer_deadline: crate::emacs_core::eval::GnuTimerTimestamp,
    ) -> Result<(), neovm_value::error::Flow> {
        // F-4: this unit body is the exact wait only while the runtime has no
        // other wake source: no live process can queue a wait notification,
        // and no wait-notifier poller is registered. Assert both premises.
        let live = ctx.processes().live_process_ids();
        assert!(
            live.is_empty(),
            "ABSENT layer: unit wait reached with live processes ({live:?}); \
             the Green/select sleep would ignore process output"
        );
        // PEER 5796: the OS-signal self-pipe half was vacuous (that slot is
        // the constant-None absent-layer value). A notifier-source assert
        // cannot be written from the poller field either: the unit runtime
        // does own a poller, but its handle is reachable only through the
        // `process.wait_notifier` hook, which is still a refusal stand-in
        // here, so nothing can publish a wake. The empty process table above
        // already covers the only other source (process output). The
        // process-table assert is therefore the real premise.
        match ctx.green_select_switch(duration)? {
            crate::emacs_core::eval::SelectTurn::Switched => Ok(()),
            crate::emacs_core::eval::SelectTurn::Block(wait_time) => {
                let now = crate::emacs_core::eval::GnuTimerTimestamp::now();
                if timer_deadline > now {
                    let sleep_for = wait_time.min(timer_deadline.duration_until(now));
                    // GNU `thread_select` (src/thread.c:613-643) releases the
                    // global lock before the timeout block, and
                    // `post_acquire_global_lock` (:141-154) delivers a pending
                    // thread-signal when the select returns.
                    if !ctx.in_active_serial_turn() {
                        ctx.sim_release_point(crate::emacs_core::threads::SimReleasePoint::Select)?;
                    }
                    if !sleep_for.is_zero() {
                        std::thread::sleep(sleep_for);
                    }
                    if ctx.in_active_serial_turn() {
                        ctx.deliver_current_turn_signal()?;
                    } else {
                        ctx.deliver_pending_sim_signal()?;
                    }
                }
                Ok(())
            }
        }
    }

    static WAIT: WaitServiceHooks = WaitServiceHooks {
        service_input_pending_with_timers: s::wait_service_input_pending_with_timers,
        service_read_char_preliminary_redisplay: s::wait_service_read_char_preliminary_redisplay,
        service_timers_without_redisplay: s::wait_service_timers_without_redisplay,
        swallow_events: s::wait_swallow_events,
        wait_for_command_input_with_idle_policy: s::wait_for_command_input_with_idle_policy,
        wait_for_resize_ack_until: s::wait_for_resize_ack_until,
        wait_for_duration_until_timer_deadline: unit_wait_for_duration_until_timer_deadline,
    };

    static TIMER: TimerServiceHooks = TimerServiceHooks {
        next_ordinary_gnu_timer_timeout_before: s::timer_next_ordinary_gnu_timer_timeout_before,
        next_idle_gnu_timer_timeout: s::timer_next_idle_gnu_timer_timeout,
    };

    static FRONTEND: FrontendServiceHooks = FrontendServiceHooks {
        apply_xwidget_frontend_event: s::frontend_apply_xwidget_frontend_event,
    };

    static DISPLAY_SERVICE: DisplayServiceHooks = DisplayServiceHooks {
        compositor_scrolling_enabled: s::display_service_compositor_scrolling_enabled,
        permits_compositor_pixel_scroll: s::display_service_permits_compositor_pixel_scroll,
        redisplay_buffer_layout_inputs: s::display_service_redisplay_buffer_layout_inputs,
    };

    static FILE_NOTIFY: FileNotifyHostQueries = FileNotifyHostQueries {
        expand_file_name: s::file_notify_expand_file_name,
        directory_file_name: s::file_notify_directory_file_name,
        file_exists_p: s::file_notify_file_exists_p,
    };

    /// The one eval unit set. `perf_enabled` is false, so the PANIC perf
    /// slots are unreachable; the sqlite installer is the recorded
    /// ASSERT-EMPTY publication (H2a).
    static SET: EvalHookSet = EvalHookSet::new(
        &LIFECYCLE,
        &PROCESS,
        &INPUT,
        &CALL_INTERACTIVELY,
        &CASE_TABLES,
        &BUFFER_KILL,
        &AUTO_SAVE,
        &KMACRO,
        &DISPLAY_QUERY,
        false,
        &PERF,
        register_core_subrs,
        s::absent_sqlite_installer,
        &WAIT,
        &TIMER,
        &FRONTEND,
        &DISPLAY_SERVICE,
        &FILE_NOTIFY,
    );

    /// `propertize`, whose body lives in this crate. The unit runtime binds
    /// the same entry shape production registers in `subrs.rs`.
    fn propertize_family_subr(name: &str) -> Option<crate::emacs_core::subr::SubrSpec> {
        use crate::emacs_core::builtins::builtin_propertize;
        use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
        use neovm_value::error::EvalResult;
        use neovm_value::value::Value;

        fn bind_propertize(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_propertize(args)
        }

        Some(match name {
            "propertize" => SubrSpec::new(
                "propertize",
                NativeFn::ContextVec(bind_propertize),
                SubrArity::new(1, None),
            ),
            _ => return None,
        })
    }

    /// Editfns subrs whose bodies live in `neovm-edit`. The unit runtime
    /// binds the same entry shape production registers in `subrs.rs`.
    fn editfns_family_subr(name: &str) -> Option<crate::emacs_core::subr::SubrSpec> {
        use crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec;
        use crate::emacs_core::subr::{FixedMin2, NativeFn, SubrArity, SubrSpec};
        use neovm_edit::emacs_core::editfns::{
            builtin_delete_region_2, builtin_erase_buffer, builtin_following_char_0,
        };
        use neovm_value::error::EvalResult;
        use neovm_value::value::Value;

        fn bind_erase_buffer(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_erase_buffer(ctx, args)
        }
        fn bind_delete_region(ctx: &mut Context, start: Value, end: Value) -> EvalResult {
            builtin_delete_region_2(ctx, start, end)
        }
        fn bind_following_char(ctx: &mut Context) -> EvalResult {
            builtin_following_char_0(ctx)
        }

        Some(match name {
            "bobp" => crate::emacs_core::builtins::buffer_subrs::BOBP_SUBR,
            "erase-buffer" => SubrSpec::new(
                "erase-buffer",
                NativeFn::ContextVec(bind_erase_buffer),
                SubrArity::new(0, Some(0)),
            )
            .disabled_command()
            .interactive(BuiltinInteractiveSpec::String("*")),
            "delete-region" => {
                SubrSpec::fixed2("delete-region", bind_delete_region, FixedMin2::Two)
                    .interactive(BuiltinInteractiveSpec::String("r"))
            }
            "following-char" => SubrSpec::fixed0("following-char", bind_following_char),
            _ => return None,
        })
    }

    #[test]
    fn unit_bobp_uses_canonical_registered_entry() {
        use crate::emacs_core::builtins::buffer_subrs::BOBP_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity};

        let expected = BOBP_SUBR;
        let bound = editfns_family_subr("bobp").expect("unit bobp descriptor");
        assert_eq!(expected.name(), "bobp");
        assert_eq!(expected.arity(), SubrArity::new(0, Some(0)));
        assert_eq!(bound.name(), expected.name());
        assert_eq!(bound.arity(), expected.arity());
        assert_eq!(bound.dispatch_kind(), expected.dispatch_kind());
        assert!(bound.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(bound.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(bound.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(bound.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let (Some(SubrFn::A0(expected_fn)), Some(SubrFn::A0(bound_fn))) =
            (expected.function(), bound.function())
        else {
            panic!("bobp retains fixed0 ABI");
        };
        assert!(std::ptr::fn_addr_eq(bound_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let id = neovm_value::intern::intern("bobp");
        let actual =
            crate::emacs_core::eval::lookup_global_subr_entry(id).expect("registered unit bobp");
        let Some(SubrFn::A0(actual_fn)) = actual.function else {
            panic!("registered fixed0 ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!((actual.min_args, actual.max_args), (0, Some(0)));
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(
            crate::emacs_core::subr::no_eval_policy(id),
            expected.no_eval_policy()
        );
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("bobp", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        assert_eq!(actual_fn(&mut context).unwrap(), Value::T);
        context.eval_str("(insert \"x\")").expect("advance point");
        assert_eq!(actual_fn(&mut context).unwrap(), Value::NIL);
    }

    /// The eval unit runtime's exact `accept-process-output` slot: GNU's
    /// timeout path with an empty process table (asserted). Any premise in
    /// which a process could produce output is an explicit ABSENT-LAYER
    /// refusal, never a silent no-op.
    fn unit_accept_process_output(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
        use neovm_value::error::{LispCondition, expect_max_args, signal};
        use neovm_value::value::{ValueKind, VecLikeType};

        expect_max_args("accept-process-output", &args, 4)?;
        assert!(
            ctx.processes().list_processes().is_empty(),
            "ABSENT-LAYER system::accept-process-output: the eval unit runtime carries no process backend"
        );
        if let Some(process) = args.first().copied() {
            if !process.is_nil() {
                assert!(
                    process.is_process(),
                    "accept-process-output: PROCESS must be a process"
                );
                panic!(
                    "ABSENT-LAYER system::accept-process-output: a process argument needs the system wait backend"
                );
            }
        }
        let seconds = match args.get(1).copied() {
            None => 0.0,
            Some(value) if value.is_nil() => 0.0,
            Some(value) => match value.kind() {
                ValueKind::Fixnum(_) => value.as_fixnum().expect("fixnum") as f64,
                ValueKind::Float => value.xfloat(),
                ValueKind::Veclike(VecLikeType::Bignum) => {
                    panic!("ABSENT-LAYER system::accept-process-output: bignum timeout")
                }
                _ => {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("numberp"), value],
                    ));
                }
            },
        };
        let millis = match args.get(2).copied() {
            None => 0,
            Some(value) if value.is_nil() => 0,
            Some(value) => value.as_fixnum().ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("fixnump"), value],
                )
            })?,
        };
        let total_secs = seconds + millis as f64 / 1000.0;
        if total_secs > 0.0 {
            let total = std::time::Duration::from_secs_f64(total_secs);
            let end_time = crate::emacs_core::eval::GnuTimerTimestamp::now().add_duration(total);
            loop {
                let now = crate::emacs_core::eval::GnuTimerTimestamp::now();
                if now >= end_time {
                    break;
                }
                let remaining = end_time.duration_until(now);
                crate::emacs_core::eval::hooks_proof::wait::wait_for_duration_until_timer_deadline(
                    ctx, remaining, end_time,
                )?;
            }
        }
        Ok(Value::NIL)
    }

    /// Misc descriptors owned by this crate, including lower host-generic bodies.
    /// The unit runtime uses the same production descriptor or entry shape.
    fn misc_family_subr(name: &str) -> Option<crate::emacs_core::subr::SubrSpec> {
        use crate::emacs_core::builtins::{
            builtin_current_time_in_context, builtin_this_single_command_keys,
            builtin_waiting_for_user_input_p_ctx,
        };
        use crate::emacs_core::misc::{builtin_make_list, builtin_string_to_unibyte};
        use crate::emacs_core::print::builtin_print_preprocess;
        use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
        use neovm_value::error::EvalResult;
        use neovm_value::value::Value;

        fn bind_make_list(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_make_list(args)
        }
        fn bind_string_to_unibyte(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_string_to_unibyte(args)
        }

        Some(match name {
            "hash-table-count" => crate::emacs_core::builtins::collections::HASH_TABLE_COUNT_SUBR,
            "subrp" => crate::emacs_core::builtins::misc_pure::SUBRP_SUBR,
            "reverse" => crate::emacs_core::builtins::misc_pure::REVERSE_SUBR,
            "identity" => crate::emacs_core::builtins::misc_pure::IDENTITY_SUBR,
            "test-completion" => crate::emacs_core::builtins::misc_eval::TEST_COMPLETION_SUBR,
            "all-completions" => crate::emacs_core::builtins::misc_eval::ALL_COMPLETIONS_SUBR,
            "try-completion" => crate::emacs_core::builtins::misc_eval::TRY_COMPLETION_SUBR,
            "command-modes" => crate::emacs_core::builtins::misc_eval::COMMAND_MODES_SUBR,
            "commandp" => crate::emacs_core::builtins::misc_eval::COMMANDP_SUBR,
            "current-time" => SubrSpec::new(
                "current-time",
                NativeFn::ContextVec(builtin_current_time_in_context),
                SubrArity::new(0, Some(0)),
            ),
            "print--preprocess" => SubrSpec::new(
                "print--preprocess",
                NativeFn::ContextVec(builtin_print_preprocess),
                SubrArity::new(1, Some(1)),
            ),
            "this-single-command-keys" => SubrSpec::new(
                "this-single-command-keys",
                NativeFn::ContextVec(builtin_this_single_command_keys),
                SubrArity::new(0, Some(0)),
            ),
            "waiting-for-user-input-p" => SubrSpec::new(
                "waiting-for-user-input-p",
                NativeFn::ContextVec(builtin_waiting_for_user_input_p_ctx),
                SubrArity::new(0, Some(0)),
            ),
            "make-char-table" => crate::emacs_core::builtins::misc_eval::MAKE_CHAR_TABLE_SUBR,
            "standard-syntax-table" => {
                crate::emacs_core::builtins::misc_pure::STANDARD_SYNTAX_TABLE_SUBR
            }
            "copy-marker" => crate::emacs_core::builtins::misc_eval::COPY_MARKER_SUBR,
            "sleep-for" => crate::emacs_core::builtins::misc_eval::SLEEP_FOR_SUBR,
            // The system owns production `accept-process-output`; the unit
            // runtime binds its own exact timeout-only entry (see above).
            "accept-process-output" => SubrSpec::new(
                "accept-process-output",
                NativeFn::ContextVec(unit_accept_process_output),
                SubrArity::new(0, Some(4)),
            ),
            "char-table-subtype" => crate::emacs_core::builtins::misc_pure::CHAR_TABLE_SUBTYPE_SUBR,
            "set-char-table-range" => {
                crate::emacs_core::builtins::misc_eval::SET_CHAR_TABLE_RANGE_SUBR
            }
            "set-syntax-table" => crate::emacs_core::builtins::misc_eval::SET_SYNTAX_TABLE_SUBR,
            "copy-syntax-table" => crate::emacs_core::builtins::misc_eval::COPY_SYNTAX_TABLE_SUBR,
            "make-list" => SubrSpec::new(
                "make-list",
                NativeFn::ContextVec(bind_make_list),
                SubrArity::new(2, Some(2)),
            ),
            "string-to-unibyte" => SubrSpec::new(
                "string-to-unibyte",
                NativeFn::ContextVec(bind_string_to_unibyte),
                SubrArity::new(1, Some(1)),
            ),
            _ => return None,
        })
    }

    #[test]
    fn unit_hash_table_count_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::collections::HASH_TABLE_COUNT_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        let expected = HASH_TABLE_COUNT_SUBR;
        let actual =
            misc_family_subr("hash-table-count").expect("real unit hash-table-count descriptor");
        assert_eq!(actual.name(), expected.name());
        assert_eq!(expected.name(), "hash-table-count");
        assert_eq!(actual.arity(), expected.arity());
        assert_eq!(actual.arity(), SubrArity::new(1, Some(1)));
        assert_eq!(actual.dispatch_kind(), expected.dispatch_kind());
        assert!(actual.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(actual.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(actual.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(actual.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(actual.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let Some(SubrFn::Many(expected_fn)) = expected.function() else {
            panic!("ContextVec ABI");
        };
        let Some(SubrFn::Many(actual_fn)) = actual.function() else {
            panic!("unit ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let entry = crate::emacs_core::eval::lookup_global_subr_entry(neovm_value::intern::intern(
            "hash-table-count",
        ))
        .expect("registered unit hash-table-count");
        let Some(SubrFn::Many(registered_fn)) = entry.function else {
            panic!("registered ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(registered_fn, expected_fn));
        assert_eq!(
            (entry.min_args, entry.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(entry.dispatch_kind, expected.dispatch_kind());
        assert!(entry.interactive_spec.is_none());
        let id = neovm_value::intern::intern(expected.name());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("hash-table-count", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        assert_eq!(
            context
                .eval_str("(let ((h (make-hash-table))) (puthash 'a 1 h) (puthash 'b 2 h) (hash-table-count h))")
                .unwrap(),
            neovm_value::value::Value::fixnum(2)
        );
        assert_eq!(
            context.eval_str(
                "(condition-case e (hash-table-count 7) (wrong-type-argument (equal e '(wrong-type-argument hash-table-p 7))))"
            ).unwrap(),
            neovm_value::value::Value::T
        );
    }

    #[test]
    fn unit_subrp_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_pure::SUBRP_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        let expected = SUBRP_SUBR;
        let actual = misc_family_subr("subrp").expect("real unit subrp descriptor");
        assert_eq!(actual.name(), expected.name());
        assert_eq!(expected.name(), "subrp");
        assert_eq!(actual.arity(), expected.arity());
        assert_eq!(actual.arity(), SubrArity::new(1, Some(1)));
        assert_eq!(actual.dispatch_kind(), expected.dispatch_kind());
        assert!(actual.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(actual.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(actual.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(actual.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(actual.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let Some(SubrFn::ManySlice(expected_fn)) = expected.function() else {
            panic!("ContextSlice ABI");
        };
        let Some(SubrFn::ManySlice(actual_fn)) = actual.function() else {
            panic!("unit ContextSlice ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let entry =
            crate::emacs_core::eval::lookup_global_subr_entry(neovm_value::intern::intern("subrp"))
                .expect("registered unit subrp");
        let Some(SubrFn::ManySlice(registered_fn)) = entry.function else {
            panic!("registered ContextSlice ABI");
        };
        assert!(std::ptr::fn_addr_eq(registered_fn, expected_fn));
        assert_eq!(
            (entry.min_args, entry.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(entry.dispatch_kind, expected.dispatch_kind());
        assert!(entry.interactive_spec.is_none());
        let id = neovm_value::intern::intern(expected.name());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("subrp", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        assert_eq!(
            context
                .eval_str(
                    "(and (subrp (symbol-function 'subrp)) (null (subrp nil)) (null (subrp 'subrp)))"
                )
                .unwrap(),
            neovm_value::value::Value::T
        );
    }

    #[test]
    fn unit_reverse_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_pure::REVERSE_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        let expected = REVERSE_SUBR;
        let actual = misc_family_subr("reverse").expect("real unit reverse descriptor");
        assert_eq!(actual.name(), expected.name());
        assert_eq!(expected.name(), "reverse");
        assert_eq!(actual.arity(), expected.arity());
        assert_eq!(actual.arity(), SubrArity::new(1, Some(1)));
        assert_eq!(actual.dispatch_kind(), expected.dispatch_kind());
        assert!(actual.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(actual.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(actual.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(actual.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(actual.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let Some(SubrFn::Many(expected_fn)) = expected.function() else {
            panic!("ContextVec ABI");
        };
        let Some(SubrFn::Many(actual_fn)) = actual.function() else {
            panic!("unit ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let entry = crate::emacs_core::eval::lookup_global_subr_entry(neovm_value::intern::intern(
            "reverse",
        ))
        .expect("registered unit reverse");
        let Some(SubrFn::Many(registered_fn)) = entry.function else {
            panic!("registered ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(registered_fn, expected_fn));
        assert_eq!(
            (entry.min_args, entry.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(entry.dispatch_kind, expected.dispatch_kind());
        assert!(entry.interactive_spec.is_none());
        let id = neovm_value::intern::intern(expected.name());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("reverse", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        assert_eq!(
            context
                .eval_str(
                    "(let ((x (list 1 2 3))) (and (equal (reverse x) '(3 2 1)) (equal x '(1 2 3))))"
                )
                .unwrap(),
            neovm_value::value::Value::T
        );
    }

    #[test]
    fn unit_classification_uses_canonical_descriptors_and_installed_entries() {
        use crate::emacs_core::builtins::misc_eval::{COMMAND_MODES_SUBR, COMMANDP_SUBR};
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        let mut context = Context::new(unit_runtime());
        for (name, expected, min, max) in [
            ("commandp", COMMANDP_SUBR, 1, Some(2)),
            ("command-modes", COMMAND_MODES_SUBR, 1, Some(1)),
        ] {
            let actual = misc_family_subr(name).expect("real unit classification descriptor");
            assert_eq!(actual.name(), expected.name());
            assert_eq!(actual.name(), name);
            assert_eq!(actual.arity(), expected.arity());
            assert_eq!(actual.arity(), SubrArity::new(min, max));
            assert_eq!(actual.dispatch_kind(), expected.dispatch_kind());
            assert!(actual.interactive_spec().is_none());
            assert!(expected.interactive_spec().is_none());
            assert_eq!(actual.no_eval_policy(), expected.no_eval_policy());
            // Both original declarations used SubrSpec::new with no policy builder;
            // SubrSpec::native defaults to Native. world_subr! adds no metadata.
            assert_eq!(actual.no_eval_policy(), NoEvalPolicy::Native);
            assert_eq!(actual.command_default(), expected.command_default());
            assert!(actual.leaf_spec().is_none());
            assert!(expected.leaf_spec().is_none());
            let entry = crate::emacs_core::eval::lookup_global_subr_entry(
                neovm_value::intern::intern(name),
            )
            .expect("installed unit classification entry");
            assert_eq!((entry.min_args, entry.max_args), (min, max));
            assert_eq!(entry.dispatch_kind, expected.dispatch_kind());
            assert!(entry.interactive_spec.is_none());
            let id = neovm_value::intern::intern(name);
            assert_eq!(no_eval_policy(id), expected.no_eval_policy());
            assert_eq!(expected.command_default(), CommandDefault::Enabled);
            assert!(
                context
                    .obarray_view()
                    .get_property(name, "disabled")
                    .unwrap_or(Value::NIL)
                    .is_nil()
            );
            assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
            match (name, expected.function(), actual.function(), entry.function) {
                (
                    "commandp",
                    Some(SubrFn::ManySlice(expected_fn)),
                    Some(SubrFn::ManySlice(actual_fn)),
                    Some(SubrFn::ManySlice(installed_fn)),
                ) => {
                    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
                    assert!(std::ptr::fn_addr_eq(installed_fn, expected_fn));
                }
                (
                    "command-modes",
                    Some(SubrFn::Many(expected_fn)),
                    Some(SubrFn::Many(actual_fn)),
                    Some(SubrFn::Many(installed_fn)),
                ) => {
                    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
                    assert!(std::ptr::fn_addr_eq(installed_fn, expected_fn));
                }
                _ => panic!("{name}: production, unit and installed ABIs must match"),
            }
        }
        assert_eq!(
            context.eval_str("(commandp 'forward-char)").unwrap(),
            neovm_value::value::Value::T,
        );
        assert!(
            context
                .eval_str("(command-modes 'forward-char)")
                .unwrap()
                .is_nil()
        );
    }

    #[test]
    fn unit_completions_use_canonical_descriptors_and_installed_entries() {
        use crate::emacs_core::builtins::misc_eval::{
            ALL_COMPLETIONS_SUBR, TEST_COMPLETION_SUBR, TRY_COMPLETION_SUBR,
        };
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        let context = Context::new(unit_runtime());
        for (name, expected) in [
            ("try-completion", TRY_COMPLETION_SUBR),
            ("all-completions", ALL_COMPLETIONS_SUBR),
            ("test-completion", TEST_COMPLETION_SUBR),
        ] {
            let actual = misc_family_subr(name).expect("real unit completion descriptor");
            assert_eq!(actual.name(), expected.name());
            assert_eq!(actual.name(), name);
            assert_eq!(actual.arity(), expected.arity());
            assert_eq!(actual.arity(), SubrArity::new(2, Some(3)));
            assert_eq!(actual.dispatch_kind(), expected.dispatch_kind());
            assert!(actual.interactive_spec().is_none());
            assert!(expected.interactive_spec().is_none());
            assert_eq!(actual.no_eval_policy(), expected.no_eval_policy());
            // The three original declarations use SubrSpec::new without a
            // policy builder. world_subr! adds no runtime policy metadata.
            assert_eq!(actual.no_eval_policy(), NoEvalPolicy::Native);
            assert_eq!(actual.command_default(), expected.command_default());
            assert!(actual.leaf_spec().is_none());
            assert!(expected.leaf_spec().is_none());
            let entry = crate::emacs_core::eval::lookup_global_subr_entry(
                neovm_value::intern::intern(name),
            )
            .expect("installed unit completion entry");
            assert_eq!((entry.min_args, entry.max_args), (2, Some(3)));
            assert_eq!(entry.dispatch_kind, expected.dispatch_kind());
            assert!(entry.interactive_spec.is_none());
            let id = neovm_value::intern::intern(name);
            assert_eq!(no_eval_policy(id), expected.no_eval_policy());
            assert_eq!(expected.command_default(), CommandDefault::Enabled);
            assert!(
                context
                    .obarray_view()
                    .get_property(name, "disabled")
                    .unwrap_or(Value::NIL)
                    .is_nil()
            );
            assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
            match (expected.function(), actual.function(), entry.function) {
                (
                    Some(SubrFn::Many(expected_fn)),
                    Some(SubrFn::Many(actual_fn)),
                    Some(SubrFn::Many(installed_fn)),
                ) => {
                    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
                    assert!(std::ptr::fn_addr_eq(installed_fn, expected_fn));
                }
                _ => panic!("{name}: production, unit and installed ContextVec ABIs must match"),
            }
        }
    }

    #[test]
    fn unit_identity_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_pure::IDENTITY_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        let expected = IDENTITY_SUBR;
        let actual = misc_family_subr("identity").expect("real unit identity descriptor");
        assert_eq!(actual.name(), expected.name());
        assert_eq!(expected.name(), "identity");
        assert_eq!(actual.arity(), expected.arity());
        assert_eq!(actual.arity(), SubrArity::new(1, Some(1)));
        assert_eq!(actual.dispatch_kind(), expected.dispatch_kind());
        assert!(actual.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(actual.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(actual.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(actual.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(actual.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let Some(SubrFn::Many(expected_fn)) = expected.function() else {
            panic!("ContextVec ABI");
        };
        let Some(SubrFn::Many(actual_fn)) = actual.function() else {
            panic!("unit ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let entry = crate::emacs_core::eval::lookup_global_subr_entry(neovm_value::intern::intern(
            "identity",
        ))
        .expect("registered unit identity");
        let Some(SubrFn::Many(registered_fn)) = entry.function else {
            panic!("registered ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(registered_fn, expected_fn));
        assert_eq!(
            (entry.min_args, entry.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(entry.dispatch_kind, expected.dispatch_kind());
        assert!(entry.interactive_spec.is_none());
        let id = neovm_value::intern::intern(expected.name());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("identity", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        assert_eq!(
            context
                .eval_str("(let ((x (list 1))) (eq x (identity x)))")
                .unwrap(),
            neovm_value::value::Value::T
        );
    }

    #[test]
    fn unit_make_char_table_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_eval::MAKE_CHAR_TABLE_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_value::chartab::{
            builtin_char_table_subtype, char_table_default, char_table_extra_slot_value, ct_ref,
            is_char_table,
        };
        use neovm_value::intern::intern;
        use neovm_value::value::Value;

        let expected = MAKE_CHAR_TABLE_SUBR;
        let descriptor = misc_family_subr("make-char-table")
            .expect("unit runtime uses the production descriptor");
        assert_eq!(expected.name(), "make-char-table");
        assert_eq!(descriptor.name(), expected.name());
        assert_eq!(descriptor.arity(), expected.arity());
        assert_eq!(expected.arity(), SubrArity::new(1, Some(2)));
        assert_eq!(descriptor.dispatch_kind(), expected.dispatch_kind());
        assert!(descriptor.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(descriptor.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(descriptor.command_default(), expected.command_default());
        assert!(descriptor.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let (Some(SubrFn::Many(expected_fn)), Some(SubrFn::Many(descriptor_fn))) =
            (expected.function(), descriptor.function())
        else {
            panic!("make-char-table retains the ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(descriptor_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let id = intern("make-char-table");
        let actual = crate::emacs_core::eval::lookup_global_subr_entry(id)
            .expect("registered unit make-char-table");
        let Some(SubrFn::Many(actual_fn)) = actual.function else {
            panic!("registered make-char-table ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!((actual.min_args, actual.max_args), (1, Some(2)));
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(
            context
                .obarray_view()
                .get_property("make-char-table", "disabled")
                .is_none_or(|value| value.is_nil())
        );
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());

        let purpose = Value::symbol("unit-make-char-table-purpose");
        context
            .obarray
            .put_property_id(
                purpose.as_bare_symbol_id().expect("purpose symbol"),
                intern("char-table-extra-slots"),
                Value::fixnum(2),
            )
            .expect("real extra-slot property");
        let init = Value::fixnum(29);
        let table =
            actual_fn(&mut context, vec![purpose, init]).expect("registered constructor body");
        assert!(is_char_table(&table));
        assert_eq!(builtin_char_table_subtype(vec![table]).unwrap(), purpose);
        assert_eq!(char_table_default(&table), init);
        assert_eq!(ct_ref(&table, 65), init);
        assert_eq!(char_table_extra_slot_value(&table, 0), Some(init));
        assert_eq!(char_table_extra_slot_value(&table, 1), Some(init));
        assert_eq!(char_table_extra_slot_value(&table, 2), None);
        let defaulted = actual_fn(&mut context, vec![purpose])
            .expect("registered constructor optional initializer");
        assert!(is_char_table(&defaulted));
        assert_eq!(char_table_default(&defaulted), Value::NIL);
        assert_eq!(char_table_extra_slot_value(&defaulted, 0), Some(Value::NIL));
    }

    #[test]
    fn unit_char_table_subtype_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_pure::CHAR_TABLE_SUBTYPE_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_value::chartab::make_char_table_value;
        use neovm_value::intern::intern;
        use neovm_value::value::Value;

        let expected = CHAR_TABLE_SUBTYPE_SUBR;
        let descriptor = misc_family_subr("char-table-subtype")
            .expect("unit runtime uses the production descriptor");
        assert_eq!(expected.name(), "char-table-subtype");
        assert_eq!(descriptor.name(), expected.name());
        assert_eq!(descriptor.arity(), expected.arity());
        assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
        assert_eq!(
            expected.dispatch_kind(),
            neovm_value::tagged::header::SubrDispatchKind::Builtin
        );
        assert_eq!(descriptor.dispatch_kind(), expected.dispatch_kind());
        assert!(descriptor.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(descriptor.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(descriptor.command_default(), expected.command_default());
        assert!(descriptor.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let (Some(SubrFn::Many(expected_fn)), Some(SubrFn::Many(descriptor_fn))) =
            (expected.function(), descriptor.function())
        else {
            panic!("char-table-subtype retains the ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(descriptor_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let id = intern("char-table-subtype");
        let actual = crate::emacs_core::eval::lookup_global_subr_entry(id)
            .expect("registered unit char-table-subtype");
        let Some(SubrFn::Many(actual_fn)) = actual.function else {
            panic!("registered char-table-subtype ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!((actual.min_args, actual.max_args), (1, Some(1)));
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(
            context
                .obarray_view()
                .get_property("char-table-subtype", "disabled")
                .is_none_or(|value| value.is_nil())
        );
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());

        let purpose = Value::symbol("round4-subtype-purpose");
        let table = make_char_table_value(purpose, Value::fixnum(23));
        let result = actual_fn(&mut context, vec![table]).expect("registered subtype body");
        assert_eq!(result, purpose);
        let nil_purpose = make_char_table_value(Value::NIL, Value::NIL);
        assert_eq!(
            actual_fn(&mut context, vec![nil_purpose]).unwrap(),
            Value::NIL
        );
        let bad = Value::fixnum(9);
        let error = actual_fn(&mut context, vec![bad]).unwrap_err();
        let signal = error.as_signal().expect("wrong-type signal");
        assert_eq!(signal.symbol, intern("wrong-type-argument"));
        assert_eq!(signal.data, vec![Value::symbol("char-table-p"), bad]);
        let error = actual_fn(&mut context, vec![]).unwrap_err();
        let signal = error.as_signal().expect("arity signal");
        assert_eq!(signal.symbol, intern("wrong-number-of-arguments"));
        assert_eq!(
            signal.data,
            vec![Value::symbol("char-table-subtype"), Value::fixnum(0)]
        );
    }

    #[test]
    fn unit_set_syntax_table_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_eval::SET_SYNTAX_TABLE_SUBR;
        use crate::emacs_core::eval::lookup_global_subr_entry;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_value::intern::intern;
        use neovm_value::value::Value;
        let expected = SET_SYNTAX_TABLE_SUBR;
        assert_eq!(expected.name(), "set-syntax-table");
        assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
        assert_eq!(
            expected.dispatch_kind(),
            neovm_value::tagged::header::SubrDispatchKind::Builtin
        );
        assert!(expected.interactive_spec().is_none());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(expected.leaf_spec().is_none());
        let descriptor = misc_family_subr("set-syntax-table").expect("actual unit family resolver");
        assert_eq!(descriptor.name(), expected.name());
        assert_eq!(descriptor.arity(), expected.arity());
        assert_eq!(descriptor.dispatch_kind(), expected.dispatch_kind());
        assert!(descriptor.interactive_spec().is_none());
        assert_eq!(descriptor.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(descriptor.command_default(), expected.command_default());
        assert!(descriptor.leaf_spec().is_none());
        let (Some(SubrFn::A1(descriptor_fn)), Some(SubrFn::A1(expected_fn))) =
            (descriptor.function(), expected.function())
        else {
            panic!("original A1 ABI");
        };
        assert!(std::ptr::fn_addr_eq(descriptor_fn, expected_fn));
        let mut context = crate::emacs_core::eval::Context::new(unit_runtime());
        let context = &mut context;
        let id = intern("set-syntax-table");
        let actual = lookup_global_subr_entry(id).expect("actual registered set-syntax-table");
        let (Some(SubrFn::A1(actual_fn)), Some(SubrFn::A1(expected_fn))) =
            (actual.function, expected.function())
        else {
            panic!("original registered A1 ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!(
            (actual.min_args, actual.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("set-syntax-table", "disabled")
                .is_none_or(|value| value.is_nil())
        );
        use neovm_edit::buffer::buffer::BUFFER_SLOT_SYNTAX_TABLE;
        use neovm_value::chartab::make_char_table_value;
        let current = context
            .edit
            .buffers
            .current_buffer_id()
            .expect("current buffer");
        let original =
            context.edit.buffers.get(current).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()];
        let original_local = context
            .edit
            .buffers
            .get(current)
            .unwrap()
            .slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE);
        let other = context
            .edit
            .buffers
            .create_buffer("*round4-set-syntax-other*");
        let other_original =
            context.edit.buffers.get(other).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()];
        let other_original_local = context
            .edit
            .buffers
            .get(other)
            .unwrap()
            .slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE);
        let table = make_char_table_value(Value::symbol("syntax-table"), Value::NIL);
        assert_eq!(actual_fn(context, table).unwrap().bits(), table.bits());
        assert_eq!(
            context.edit.buffers.get(current).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()]
                .bits(),
            table.bits()
        );
        assert!(
            context
                .edit
                .buffers
                .get(current)
                .unwrap()
                .slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE)
        );
        assert_eq!(
            context.edit.buffers.get(other).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()],
            other_original
        );
        assert_eq!(
            context
                .edit
                .buffers
                .get(other)
                .unwrap()
                .slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE),
            other_original_local
        );
        let other_table = make_char_table_value(Value::symbol("syntax-table"), Value::NIL);
        context.edit.buffers.set_current(other);
        assert_eq!(
            actual_fn(context, other_table).unwrap().bits(),
            other_table.bits()
        );
        assert_eq!(
            context.edit.buffers.get(other).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()]
                .bits(),
            other_table.bits()
        );
        assert_eq!(
            context.edit.buffers.get(current).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()]
                .bits(),
            table.bits()
        );
        context.edit.buffers.set_current(current);
        for bad in [
            Value::fixnum(9),
            make_char_table_value(Value::symbol("not-syntax-table"), Value::NIL),
        ] {
            let error = actual_fn(context, bad).unwrap_err();
            let signal = error.as_signal().expect("wrong type");
            assert_eq!(signal.symbol, intern("wrong-type-argument"));
            assert_eq!(signal.data, vec![Value::symbol("syntax-table-p"), bad]);
            assert_eq!(
                context.edit.buffers.get(current).unwrap().slots()
                    [BUFFER_SLOT_SYNTAX_TABLE.index()]
                .bits(),
                table.bits()
            );
        }
        // Existing public policy field: exercise the exact selected generic method read.
        let original_mode = context.symbols_with_pos_enabled;
        let positioned_purpose = context
            .tagged_heap
            .alloc_symbol_with_pos(Value::symbol("syntax-table"), Value::fixnum(17));
        let positioned = make_char_table_value(positioned_purpose, Value::NIL);
        context.symbols_with_pos_enabled = false;
        let error = actual_fn(context, positioned).unwrap_err();
        let signal = error
            .as_signal()
            .expect("bare policy rejects positioned purpose");
        assert_eq!(signal.symbol, intern("wrong-type-argument"));
        assert_eq!(
            signal.data,
            vec![Value::symbol("syntax-table-p"), positioned]
        );
        context.symbols_with_pos_enabled = true;
        assert_eq!(
            actual_fn(context, positioned).unwrap().bits(),
            positioned.bits()
        );
        context.symbols_with_pos_enabled = original_mode;
        // Keep later existing R0 helpers independent of this body fixture's slot writes.
        context.edit.buffers.get_mut(current).unwrap().slots_mut()
            [BUFFER_SLOT_SYNTAX_TABLE.index()] = original;
        context
            .edit
            .buffers
            .get_mut(current)
            .unwrap()
            .set_slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE, original_local);
        context.edit.buffers.get_mut(other).unwrap().slots_mut()
            [BUFFER_SLOT_SYNTAX_TABLE.index()] = other_original;
        context
            .edit
            .buffers
            .get_mut(other)
            .unwrap()
            .set_slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE, other_original_local);
        assert_eq!(context.edit.buffers.current_buffer_id(), Some(current));
    }

    #[test]
    fn unit_copy_syntax_table_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_eval::COPY_SYNTAX_TABLE_SUBR;
        use crate::emacs_core::eval::lookup_global_subr_entry;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_value::intern::intern;
        use neovm_value::value::Value;
        let expected = COPY_SYNTAX_TABLE_SUBR;
        assert_eq!(expected.name(), "copy-syntax-table");
        assert_eq!(expected.arity(), SubrArity::new(0, Some(1)));
        assert_eq!(
            expected.dispatch_kind(),
            neovm_value::tagged::header::SubrDispatchKind::Builtin
        );
        assert!(expected.interactive_spec().is_none());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(expected.leaf_spec().is_none());
        let descriptor =
            misc_family_subr("copy-syntax-table").expect("actual unit family resolver");
        assert_eq!(descriptor.name(), expected.name());
        assert_eq!(descriptor.arity(), expected.arity());
        assert_eq!(descriptor.dispatch_kind(), expected.dispatch_kind());
        assert!(descriptor.interactive_spec().is_none());
        assert_eq!(descriptor.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(descriptor.command_default(), expected.command_default());
        assert!(descriptor.leaf_spec().is_none());
        let (Some(SubrFn::Many(descriptor_fn)), Some(SubrFn::Many(expected_fn))) =
            (descriptor.function(), expected.function())
        else {
            panic!("original Many ABI");
        };
        assert!(std::ptr::fn_addr_eq(descriptor_fn, expected_fn));
        let mut context = crate::emacs_core::eval::Context::new(unit_runtime());
        let context = &mut context;
        let id = intern("copy-syntax-table");
        let actual = lookup_global_subr_entry(id).expect("actual registered copy-syntax-table");
        let (Some(SubrFn::Many(actual_fn)), Some(SubrFn::Many(expected_fn))) =
            (actual.function, expected.function())
        else {
            panic!("original registered Many ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!(
            (actual.min_args, actual.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("copy-syntax-table", "disabled")
                .is_none_or(|value| value.is_nil())
        );
        use neovm_value::chartab::{
            char_table_default, char_table_extra_slot_value, char_table_set_char_direct, ct_ref,
            is_char_table, make_char_table_value, make_char_table_with_extra_slots,
        };
        use neovm_value::tagged::SymbolMode;
        let current = context.edit.buffers.current_buffer_id();
        let standard =
            neovm_text::emacs_core::syntax::builtin_standard_syntax_table(vec![]).unwrap();
        let standard_a = ct_ref(&standard, 'a' as i64);
        let defaulted = actual_fn(context, vec![]).expect("default standard source");
        let nil_source = actual_fn(context, vec![Value::NIL]).expect("nil standard source");
        assert!(is_char_table(&defaulted) && is_char_table(&nil_source));
        assert_ne!(defaulted.bits(), standard.bits());
        assert_ne!(nil_source.bits(), standard.bits());
        assert_ne!(nil_source.bits(), defaulted.bits());
        assert!(char_table_default(&defaulted).is_nil());
        assert!(char_table_default(&nil_source).is_nil());
        assert_eq!(
            defaulted.as_char_table_obj().unwrap().parent().bits(),
            standard.bits()
        );
        assert_eq!(
            nil_source.as_char_table_obj().unwrap().parent().bits(),
            standard.bits()
        );
        assert_eq!(ct_ref(&defaulted, 'a' as i64).bits(), standard_a.bits());
        let purpose = Value::symbol("syntax-table");
        let parent = make_char_table_value(purpose, Value::fixnum(77));
        let source = make_char_table_with_extra_slots(purpose, Value::fixnum(31), 2);
        let shared = Value::cons(Value::fixnum(2), Value::NIL);
        source
            .with_char_table_mut(|object| {
                object.set_parent(parent);
                object.set_extra(0, shared);
                object.set_extra(1, Value::fixnum(9));
            })
            .unwrap();
        char_table_set_char_direct(source, 0x1234, shared, SymbolMode::Bare);
        let copied = actual_fn(context, vec![source]).expect("explicit source");
        assert_ne!(copied.bits(), source.bits());
        assert_eq!(
            copied.as_char_table_obj().unwrap().purpose().bits(),
            purpose.bits()
        );
        assert!(char_table_default(&copied).is_nil());
        assert_eq!(char_table_default(&source), Value::fixnum(31));
        assert_eq!(
            copied.as_char_table_obj().unwrap().parent().bits(),
            parent.bits()
        );
        assert_eq!(
            char_table_extra_slot_value(&copied, 0).unwrap().bits(),
            shared.bits()
        );
        assert_eq!(
            char_table_extra_slot_value(&copied, 1),
            Some(Value::fixnum(9))
        );
        assert_eq!(char_table_extra_slot_value(&copied, 2), None);
        assert_eq!(
            ct_ref(&copied, 0x1234).bits(),
            shared.bits(),
            "ordinary leaf Values remain shared"
        );
        assert_ne!(
            copied
                .as_char_table_obj()
                .unwrap()
                .content(0)
                .unwrap()
                .bits(),
            source
                .as_char_table_obj()
                .unwrap()
                .content(0)
                .unwrap()
                .bits(),
            "subtable storage must be fresh"
        );
        char_table_set_char_direct(copied, 0x1234, Value::fixnum(44), SymbolMode::Bare);
        assert_eq!(ct_ref(&source, 0x1234).bits(), shared.bits());
        assert_eq!(ct_ref(&copied, 0x1234), Value::fixnum(44));
        char_table_set_char_direct(defaulted, 'a' as i64, Value::fixnum(45), SymbolMode::Bare);
        assert_eq!(ct_ref(&standard, 'a' as i64).bits(), standard_a.bits());
        for bad in [
            Value::fixnum(9),
            make_char_table_value(Value::symbol("not-syntax-table"), Value::NIL),
        ] {
            let error = actual_fn(context, vec![bad]).unwrap_err();
            let signal = error.as_signal().expect("wrong type");
            assert_eq!(signal.symbol, intern("wrong-type-argument"));
            assert_eq!(signal.data, vec![Value::symbol("syntax-table-p"), bad]);
        }
        let error = actual_fn(context, vec![Value::NIL, Value::NIL]).unwrap_err();
        let signal = error.as_signal().expect("wrong arity");
        assert_eq!(signal.symbol, intern("wrong-number-of-arguments"));
        assert_eq!(
            signal.data,
            vec![Value::symbol("copy-syntax-table"), Value::fixnum(2)]
        );
        let original_mode = context.symbols_with_pos_enabled;
        let positioned_purpose = context
            .tagged_heap
            .alloc_symbol_with_pos(purpose, Value::fixnum(17));
        let positioned = make_char_table_value(positioned_purpose, Value::NIL);
        context.symbols_with_pos_enabled = false;
        let error = actual_fn(context, vec![positioned]).unwrap_err();
        let signal = error
            .as_signal()
            .expect("bare policy rejects positioned purpose");
        assert_eq!(signal.symbol, intern("wrong-type-argument"));
        assert_eq!(
            signal.data,
            vec![Value::symbol("syntax-table-p"), positioned]
        );
        context.symbols_with_pos_enabled = true;
        let positioned_copy =
            actual_fn(context, vec![positioned]).expect("positioned policy projects purpose");
        assert_eq!(
            positioned_copy
                .as_char_table_obj()
                .unwrap()
                .purpose()
                .bits(),
            positioned_purpose.bits()
        );
        context.symbols_with_pos_enabled = original_mode;
        assert_eq!(context.edit.buffers.current_buffer_id(), current);
    }

    #[test]
    fn unit_standard_syntax_table_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_pure::STANDARD_SYNTAX_TABLE_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_value::chartab::{builtin_char_table_subtype, is_char_table};
        use neovm_value::intern::intern;
        use neovm_value::tagged::header::SubrDispatchKind;
        use neovm_value::value::Value;

        let expected = STANDARD_SYNTAX_TABLE_SUBR;
        let descriptor = misc_family_subr("standard-syntax-table")
            .expect("unit runtime uses the production descriptor");
        assert_eq!(expected.name(), "standard-syntax-table");
        assert_eq!(descriptor.name(), expected.name());
        assert_eq!(descriptor.arity(), expected.arity());
        assert_eq!(expected.arity(), SubrArity::new(0, Some(0)));
        assert_eq!(descriptor.dispatch_kind(), expected.dispatch_kind());
        assert_eq!(expected.dispatch_kind(), SubrDispatchKind::Builtin);
        assert!(descriptor.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(descriptor.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(descriptor.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(descriptor.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let (Some(SubrFn::Many(expected_fn)), Some(SubrFn::Many(descriptor_fn))) =
            (expected.function(), descriptor.function())
        else {
            panic!("standard-syntax-table retains the ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(descriptor_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let id = intern("standard-syntax-table");
        let actual = crate::emacs_core::eval::lookup_global_subr_entry(id)
            .expect("registered unit standard-syntax-table");
        let Some(SubrFn::Many(actual_fn)) = actual.function else {
            panic!("registered standard-syntax-table ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!((actual.min_args, actual.max_args), (0, Some(0)));
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert_eq!(
            context
                .obarray_view()
                .get_property("standard-syntax-table", "disabled")
                .unwrap_or(Value::NIL),
            Value::NIL
        );

        let table = actual_fn(&mut context, vec![]).expect("registered standard syntax body");
        assert!(is_char_table(&table));
        assert_eq!(
            builtin_char_table_subtype(vec![table]).unwrap(),
            Value::symbol("syntax-table")
        );
        let again = actual_fn(&mut context, vec![]).expect("registered cached standard syntax");
        assert_eq!(
            again.bits(),
            table.bits(),
            "the standard table is canonical"
        );
    }

    #[test]
    fn unit_copy_marker_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_eval::COPY_MARKER_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_edit::buffer::{EmacsBytePos, LispCharPos1};
        use neovm_edit::emacs_core::marker::{
            make_registered_buffer_marker, marker_logical_fields,
        };
        use neovm_value::intern::intern;
        use neovm_value::value::Value;

        let expected = COPY_MARKER_SUBR;
        let descriptor = misc_family_subr("copy-marker")
            .expect("unit runtime uses the production marker descriptor");
        assert_eq!(expected.name(), "copy-marker");
        assert_eq!(descriptor.name(), expected.name());
        assert_eq!(descriptor.arity(), expected.arity());
        assert_eq!(expected.arity(), SubrArity::new(0, Some(2)));
        assert_eq!(descriptor.dispatch_kind(), expected.dispatch_kind());
        assert_eq!(
            expected.dispatch_kind(),
            neovm_value::tagged::header::SubrDispatchKind::Builtin
        );
        assert!(descriptor.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(descriptor.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(descriptor.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(descriptor.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let (Some(SubrFn::ManySlice(expected_fn)), Some(SubrFn::ManySlice(descriptor_fn))) =
            (expected.function(), descriptor.function())
        else {
            panic!("copy-marker retains the ContextSlice ABI");
        };
        assert!(std::ptr::fn_addr_eq(descriptor_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let id = intern("copy-marker");
        let actual = crate::emacs_core::eval::lookup_global_subr_entry(id)
            .expect("registered unit copy-marker");
        let Some(SubrFn::ManySlice(actual_fn)) = actual.function else {
            panic!("registered copy-marker ContextSlice ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!((actual.min_args, actual.max_args), (0, Some(2)));
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("copy-marker", "disabled")
                .is_none_or(|value| value.is_nil())
        );
        let context = &mut context;
        let detached = actual_fn(context, &[]).expect("registered no-argument marker copy");
        let second = actual_fn(context, &[Value::NIL]).expect("registered nil marker copy");
        assert!(detached.is_marker() && second.is_marker());
        assert_ne!(
            detached.bits(),
            second.bits(),
            "each copy allocates a fresh marker"
        );
        assert_eq!(marker_logical_fields(&detached), Some((None, None, false)));
        let advancing = actual_fn(context, &[Value::NIL, Value::T])
            .expect("registered detached marker with insertion type");
        assert_eq!(marker_logical_fields(&advancing), Some((None, None, true)));

        let current = context
            .edit
            .buffers
            .current_buffer_id()
            .expect("current buffer");
        let source_buffer = context
            .edit
            .buffers
            .create_buffer("*registered-copy-marker-source*");
        assert_ne!(
            source_buffer, current,
            "copy must keep a noncurrent source buffer"
        );
        context
            .edit
            .buffers
            .get_mut(source_buffer)
            .unwrap()
            .insert("a中b");
        let source = make_registered_buffer_marker(
            &mut context.edit.buffers,
            source_buffer,
            LispCharPos1::new(2),
            true,
        );
        let copied = actual_fn(context, &[source]).expect("registered marker source copy");
        let typed = actual_fn(context, &[source, Value::T]).expect("registered typed marker copy");
        assert_ne!(copied.bits(), source.bits());
        assert_ne!(typed.bits(), source.bits());
        assert_ne!(typed.bits(), copied.bits());
        assert_eq!(
            marker_logical_fields(&copied),
            Some((Some(source_buffer), Some(LispCharPos1::new(2)), false)),
            "an omitted insertion type is nil, not inherited from the source"
        );
        assert_eq!(
            marker_logical_fields(&typed),
            Some((Some(source_buffer), Some(LispCharPos1::new(2)), true))
        );
        // All three marker objects must be on the actual source buffer's chain.
        let buffer = context.edit.buffers.get_mut(source_buffer).unwrap();
        buffer.goto_emacs_byte_pos(EmacsBytePos::new(1));
        buffer.insert("X");
        assert_eq!(
            marker_logical_fields(&source).unwrap().1,
            Some(LispCharPos1::new(3))
        );
        assert_eq!(
            marker_logical_fields(&copied).unwrap().1,
            Some(LispCharPos1::new(2))
        );
        assert_eq!(
            marker_logical_fields(&typed).unwrap().1,
            Some(LispCharPos1::new(3))
        );

        assert_eq!(context.edit.buffers.current_buffer_id(), Some(current));
        let full_end = context.edit.buffers.get(current).unwrap().z_lisp_char_pos();
        let numeric = actual_fn(context, &[Value::fixnum(Value::MOST_POSITIVE_FIXNUM)])
            .expect("registered numeric copy in the current buffer");
        assert_eq!(
            marker_logical_fields(&numeric),
            Some((Some(current), Some(full_end), false))
        );
    }

    macro_rules! same_subr_entry {
        ($expected:expr, $actual:expr) => {{
            use crate::emacs_core::eval::subr_abi::SubrFn;
            match ($expected.function(), $actual.function()) {
                (Some(SubrFn::Many(a)), Some(SubrFn::Many(b))) => a as usize == b as usize,
                (Some(SubrFn::ManyNoContext(a)), Some(SubrFn::ManyNoContext(b))) => {
                    a as usize == b as usize
                }
                (Some(SubrFn::ManySlice(a)), Some(SubrFn::ManySlice(b))) => {
                    a as usize == b as usize
                }
                (Some(SubrFn::A0(a)), Some(SubrFn::A0(b))) => a as usize == b as usize,
                (Some(SubrFn::A1(a)), Some(SubrFn::A1(b))) => a as usize == b as usize,
                (Some(SubrFn::A2(a)), Some(SubrFn::A2(b))) => a as usize == b as usize,
                (Some(SubrFn::A3(a)), Some(SubrFn::A3(b))) => a as usize == b as usize,
                (Some(SubrFn::A4(a)), Some(SubrFn::A4(b))) => a as usize == b as usize,
                (Some(SubrFn::A5(a)), Some(SubrFn::A5(b))) => a as usize == b as usize,
                (Some(SubrFn::A6(a)), Some(SubrFn::A6(b))) => a as usize == b as usize,
                (Some(SubrFn::A7(a)), Some(SubrFn::A7(b))) => a as usize == b as usize,
                (Some(SubrFn::A8(a)), Some(SubrFn::A8(b))) => a as usize == b as usize,
                _ => false,
            }
        }};
    }

    macro_rules! same_registered_subr_entry {
        ($expected:expr, $actual:expr) => {{
            use crate::emacs_core::eval::subr_abi::SubrFn;
            match ($expected.function(), $actual.function) {
                (Some(SubrFn::Many(a)), Some(SubrFn::Many(b))) => a as usize == b as usize,
                (Some(SubrFn::ManyNoContext(a)), Some(SubrFn::ManyNoContext(b))) => {
                    a as usize == b as usize
                }
                (Some(SubrFn::ManySlice(a)), Some(SubrFn::ManySlice(b))) => {
                    a as usize == b as usize
                }
                (Some(SubrFn::A0(a)), Some(SubrFn::A0(b))) => a as usize == b as usize,
                (Some(SubrFn::A1(a)), Some(SubrFn::A1(b))) => a as usize == b as usize,
                (Some(SubrFn::A2(a)), Some(SubrFn::A2(b))) => a as usize == b as usize,
                (Some(SubrFn::A3(a)), Some(SubrFn::A3(b))) => a as usize == b as usize,
                (Some(SubrFn::A4(a)), Some(SubrFn::A4(b))) => a as usize == b as usize,
                (Some(SubrFn::A5(a)), Some(SubrFn::A5(b))) => a as usize == b as usize,
                (Some(SubrFn::A6(a)), Some(SubrFn::A6(b))) => a as usize == b as usize,
                (Some(SubrFn::A7(a)), Some(SubrFn::A7(b))) => a as usize == b as usize,
                (Some(SubrFn::A8(a)), Some(SubrFn::A8(b))) => a as usize == b as usize,
                _ => false,
            }
        }};
    }

    #[test]
    fn unit_sleep_for_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_eval::SLEEP_FOR_SUBR;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_value::intern::intern;
        use neovm_value::value::Value;

        let expected = SLEEP_FOR_SUBR;
        let descriptor = misc_family_subr("sleep-for").expect("real unit sleep-for descriptor");
        assert_eq!(expected.name(), "sleep-for");
        assert_eq!(descriptor.name(), "sleep-for");
        assert_eq!(descriptor.arity(), expected.arity());
        assert_eq!(expected.arity(), SubrArity::new(1, Some(2)));
        assert!(
            same_subr_entry!(expected, descriptor),
            "unit family does not copy the canonical sleep-for static"
        );
        assert_eq!(descriptor.dispatch_kind(), expected.dispatch_kind());
        assert_eq!(
            expected.dispatch_kind(),
            neovm_value::tagged::header::SubrDispatchKind::Builtin
        );
        assert!(descriptor.interactive_spec().is_none());
        assert_eq!(descriptor.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert!(descriptor.leaf_spec().is_none());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);

        let mut context = Context::new(unit_runtime());
        let id = intern("sleep-for");
        let actual = crate::emacs_core::eval::lookup_global_subr_entry(id)
            .expect("registered unit sleep-for");
        assert!(
            same_registered_subr_entry!(expected, actual),
            "registered entry is not the canonical sleep-for static"
        );
        assert_eq!((actual.min_args, actual.max_args), (1, Some(2)));
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());

        assert_eq!(
            context.eval_str("(sleep-for 0)").expect("zero sleep"),
            Value::NIL
        );
        assert!(
            context.eval_str("(sleep-for \"x\")").is_err(),
            "sleep-for rejects a non-number"
        );
        let started = std::time::Instant::now();
        assert_eq!(
            context.eval_str("(sleep-for 0.02)").expect("short sleep"),
            Value::NIL
        );
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(10),
            "the eval-only wait did not wait: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn unit_accept_process_output_is_the_exact_timeout_path() {
        use neovm_value::value::Value;

        let mut context = Context::new(unit_runtime());
        assert!(
            context.processes().list_processes().is_empty(),
            "the accepted unit premise is an empty process table"
        );
        assert_eq!(
            context
                .eval_str("(accept-process-output nil 0)")
                .expect("zero-timeout accept"),
            Value::NIL
        );
        let started = std::time::Instant::now();
        assert_eq!(
            context
                .eval_str("(accept-process-output nil 0.02)")
                .expect("short-timeout accept"),
            Value::NIL
        );
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(10),
            "the unit accept timeout did not wait: {:?}",
            started.elapsed()
        );
        assert!(
            context
                .eval_str("(accept-process-output nil \"x\")")
                .is_err(),
            "a non-number timeout is refused"
        );
    }

    #[test]
    fn unit_set_char_table_range_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_eval::SET_CHAR_TABLE_RANGE_SUBR;
        use crate::emacs_core::eval::data::window_state::current_char_table_layout_revision;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_value::chartab::{char_table_default, ct_ref, make_char_table_value};
        use neovm_value::intern::intern;
        use neovm_value::value::{Value, char_table_write_tick};
        let expected = SET_CHAR_TABLE_RANGE_SUBR;
        let descriptor = misc_family_subr("set-char-table-range")
            .expect("unit uses production range descriptor");
        assert_eq!(descriptor.name(), expected.name());
        assert_eq!(descriptor.arity(), expected.arity());
        assert_eq!(descriptor.dispatch_kind(), expected.dispatch_kind());
        assert!(descriptor.interactive_spec().is_none());
        assert_eq!(descriptor.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(descriptor.command_default(), expected.command_default());
        assert!(descriptor.leaf_spec().is_none());
        let (Some(SubrFn::Many(expected_fn)), Some(SubrFn::Many(descriptor_fn))) =
            (expected.function(), descriptor.function())
        else {
            panic!("range setter retains ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(descriptor_fn, expected_fn));
        let mut context = Context::new(unit_runtime());
        let id = intern("set-char-table-range");
        let actual = crate::emacs_core::eval::lookup_global_subr_entry(id)
            .expect("registered unit range setter");
        let Some(SubrFn::Many(actual_fn)) = actual.function else {
            panic!("registered range setter retains ContextVec ABI");
        };
        assert!(
            std::ptr::fn_addr_eq(actual_fn, expected_fn),
            "actual={actual_fn:p} expected={expected_fn:p} delta={:#x}",
            (actual_fn as usize).abs_diff(expected_fn as usize)
        );
        let context = &mut context;
        assert_eq!(expected.name(), "set-char-table-range");
        assert_eq!(expected.arity(), SubrArity::new(3, Some(3)));
        assert_eq!(
            expected.dispatch_kind(),
            neovm_value::tagged::header::SubrDispatchKind::Builtin
        );
        assert_eq!(
            (actual.min_args, actual.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(expected.interactive_spec().is_none());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(
            context
                .obarray_view()
                .get_property("set-char-table-range", "disabled")
                .is_none_or(|value| value.is_nil())
        );
        assert!(expected.leaf_spec().is_none());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        // These direct lower calls allocate without evaluator safepoints.
        let table = make_char_table_value(Value::symbol("round4-range-purpose"), Value::fixnum(1));
        let before_tick = char_table_write_tick();
        let before_layout = current_char_table_layout_revision();
        assert_eq!(
            actual_fn(context, vec![table, Value::NIL, Value::fixnum(42)]).unwrap(),
            Value::fixnum(42)
        );
        assert_eq!(char_table_default(&table), Value::fixnum(42));
        assert_ne!(char_table_write_tick(), before_tick);
        assert_ne!(current_char_table_layout_revision(), before_layout);
        assert_eq!(
            actual_fn(context, vec![table, Value::T, Value::fixnum(7)]).unwrap(),
            Value::fixnum(7)
        );
        assert_eq!(
            char_table_default(&table),
            Value::fixnum(42),
            "t retains the default slot"
        );
        assert_eq!(ct_ref(&table, 65), Value::fixnum(7));
        assert_eq!(ct_ref(&table, 0x3f_ffff), Value::fixnum(7));
        assert_eq!(
            actual_fn(
                context,
                vec![table, Value::fixnum(0x4e2d), Value::fixnum(9)]
            )
            .unwrap(),
            Value::fixnum(9)
        );
        assert_eq!(ct_ref(&table, 0x4e2d), Value::fixnum(9));

        let payload = Value::vector(vec![Value::fixnum(17)]);
        let range = Value::cons(Value::fixnum(126), Value::fixnum(129));
        let returned = actual_fn(context, vec![table, range, payload]).unwrap();
        assert_eq!(returned.bits(), payload.bits());
        for ch in 126..=129 {
            assert_eq!(ct_ref(&table, ch).bits(), payload.bits());
        }
        assert_eq!(ct_ref(&table, 125), Value::fixnum(7));
        assert_eq!(ct_ref(&table, 130), Value::fixnum(7));
        let reverse = Value::cons(Value::fixnum(90), Value::fixnum(65));
        assert_eq!(
            actual_fn(context, vec![table, reverse, Value::fixnum(10)]).unwrap(),
            Value::fixnum(10)
        );
        assert_eq!(ct_ref(&table, 65), Value::fixnum(7));

        let tick = char_table_write_tick();
        let error = actual_fn(context, vec![]).unwrap_err();
        let signal = error.as_signal().expect("arity signal");
        assert_eq!(signal.symbol, intern("wrong-number-of-arguments"));
        assert_eq!(
            signal.data,
            vec![Value::symbol("set-char-table-range"), Value::fixnum(0)]
        );
        assert_eq!(
            char_table_write_tick(),
            tick,
            "arity errors precede the write tick"
        );

        let bad_table = Value::fixnum(9);
        let bad_range = Value::string("invalid");
        let tick = char_table_write_tick();
        let layout = current_char_table_layout_revision();
        let error = actual_fn(context, vec![bad_table, bad_range, Value::NIL]).unwrap_err();
        let signal = error.as_signal().expect("table validation signal");
        assert_eq!(signal.symbol, intern("wrong-type-argument"));
        assert_eq!(signal.data, vec![Value::symbol("char-table-p"), bad_table]);
        assert_ne!(
            char_table_write_tick(),
            tick,
            "the original error-side tick is retained"
        );
        assert_eq!(current_char_table_layout_revision(), layout);

        for (car, cdr, offending) in [
            (Value::fixnum(-1), Value::fixnum(65), Value::fixnum(-1)),
            (Value::fixnum(65), bad_range, bad_range),
        ] {
            let pair = Value::cons(car, cdr);
            let layout = current_char_table_layout_revision();
            let error = actual_fn(context, vec![table, pair, Value::NIL]).unwrap_err();
            let signal = error.as_signal().expect("endpoint validation signal");
            assert_eq!(signal.symbol, intern("wrong-type-argument"));
            assert_eq!(signal.data, vec![Value::symbol("characterp"), offending]);
            assert_eq!(current_char_table_layout_revision(), layout);
        }

        // Exercise the real TextHost variable view, not the no-view style helper.
        let previous_style = context
            .variables()
            .value_by_name("text-quoting-style")
            .unwrap_or(Value::NIL);
        for (style, message) in [
            ("grave", "Invalid RANGE argument to `set-char-table-range'"),
            (
                "straight",
                "Invalid RANGE argument to 'set-char-table-range'",
            ),
            (
                "curve",
                "Invalid RANGE argument to \u{2018}set-char-table-range\u{2019}",
            ),
        ] {
            context.set_variable("text-quoting-style", Value::symbol(style));
            let table = make_char_table_value(Value::NIL, Value::NIL);
            for bad in [Value::fixnum(-1), Value::string("invalid")] {
                let layout = current_char_table_layout_revision();
                let error = actual_fn(context, vec![table, bad, Value::NIL]).unwrap_err();
                let signal = error.as_signal().expect("invalid-range signal");
                assert_eq!(signal.symbol, intern("error"));
                assert_eq!(signal.data.len(), 1);
                assert_eq!(signal.data[0].as_utf8_str(), Some(message));
                assert_eq!(current_char_table_layout_revision(), layout);
            }
        }
        context.set_variable("text-quoting-style", previous_style);
    }

    /// String subrs whose bodies live in this crate. The unit runtime binds
    /// the same entry shape production registers in `subrs.rs`.
    fn strings_family_subr(name: &str) -> Option<crate::emacs_core::subr::SubrSpec> {
        use crate::emacs_core::builtins::{builtin_concat_slice, builtin_unibyte_string};
        use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
        use neovm_value::error::EvalResult;
        use neovm_value::value::Value;

        fn bind_concat(_ctx: &mut Context, args: &[Value]) -> EvalResult {
            builtin_concat_slice(args)
        }
        fn bind_unibyte_string(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_unibyte_string(args)
        }

        Some(match name {
            "substring" => crate::emacs_core::builtins::strings::SUBSTRING_SUBR,
            "number-to-string" => crate::emacs_core::builtins::strings::NUMBER_TO_STRING_SUBR,
            "string-to-multibyte" => crate::emacs_core::builtins::strings::STRING_TO_MULTIBYTE_SUBR,
            "base64-encode-string" => {
                crate::emacs_core::builtins::strings::BASE64_ENCODE_STRING_SUBR
            }
            "concat" => SubrSpec::new(
                "concat",
                NativeFn::ContextSlice(bind_concat),
                SubrArity::new(0, None),
            ),
            "unibyte-string" => SubrSpec::new(
                "unibyte-string",
                NativeFn::ContextVec(bind_unibyte_string),
                SubrArity::new(0, None),
            ),
            _ => return None,
        })
    }

    #[test]
    fn unit_substring_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::strings::SUBSTRING_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_value::intern::intern;
        use neovm_value::value::Value;
        let mut context = Context::new(unit_runtime());
        let expected = SUBSTRING_SUBR;
        let selected = strings_family_subr("substring").expect("real unit substring descriptor");
        let id = intern("substring");
        let actual =
            crate::emacs_core::eval::lookup_global_subr_entry(id).expect("installed substring");
        let (
            Some(SubrFn::ManySlice(expected_fn)),
            Some(SubrFn::ManySlice(selected_fn)),
            Some(SubrFn::ManySlice(actual_fn)),
        ) = (expected.function(), selected.function(), actual.function)
        else {
            panic!("substring retains ContextSlice");
        };
        assert!(std::ptr::fn_addr_eq(selected_fn, expected_fn));
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!(expected.name(), "substring");
        assert_eq!(selected.name(), expected.name());
        assert_eq!(expected.arity(), SubrArity::new(1, Some(3)));
        assert_eq!(selected.arity(), expected.arity());
        assert_eq!((actual.min_args, actual.max_args), (1, Some(3)));
        assert_eq!(selected.dispatch_kind(), expected.dispatch_kind());
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(expected.interactive_spec().is_none());
        assert!(selected.interactive_spec().is_none());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(selected.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert_eq!(selected.command_default(), expected.command_default());
        assert!(
            context
                .obarray_view()
                .get_property("substring", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        assert!(expected.leaf_spec().is_none());
        assert!(selected.leaf_spec().is_none());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        let result = actual_fn(&mut context, &[Value::string("abc"), Value::fixnum(1)]).unwrap();
        assert_eq!(result.as_lisp_string().unwrap().as_bytes(), b"bc");
    }

    #[test]
    fn unit_substring_runs_registered_string_vector_and_property_body() {
        let mut runtime = Context::new(unit_runtime());
        let context = &mut runtime;
        let call = |context: &mut Context, args: Vec<neovm_value::value::Value>| {
            context.apply(neovm_value::value::Value::symbol("substring"), args)
        };
        use neovm_value::error::FlowRef;
        use neovm_value::heap_types::LispString;
        use neovm_value::value::Value;

        let multi = Value::string("aλb");
        let result = call(context, vec![multi, Value::fixnum(1), Value::fixnum(2)]).unwrap();
        assert_eq!(result.as_lisp_string().unwrap().as_bytes(), "λ".as_bytes());
        assert!(result.as_lisp_string().unwrap().is_multibyte());

        let raw = Value::heap_string(LispString::from_unibyte(vec![0xff, b'a', 0xfe]));
        let result = call(context, vec![raw, Value::fixnum(0), Value::fixnum(1)]).unwrap();
        assert_eq!(result.as_lisp_string().unwrap().as_bytes(), &[0xff]);
        assert!(!result.as_lisp_string().unwrap().is_multibyte());

        let vector = Value::vector(vec![Value::fixnum(1), Value::fixnum(2), Value::fixnum(3)]);
        let result = call(context, vec![vector, Value::fixnum(-2), Value::NIL]).unwrap();
        let elements = result.as_vector_data().expect("substring vector result");
        assert_eq!(elements.len(), 2);
        assert_eq!(elements.at(0), Value::fixnum(2));
        assert_eq!(elements.at(1), Value::fixnum(3));
        assert!(!neovm_value::value::eq_value(&result, &vector));

        let source = Value::string("abcd");
        let face = Value::symbol("face");
        let bold = Value::symbol("bold");
        let mut properties = neovm_edit::buffer::text_props::TextPropertyTable::new();
        assert!(properties.put_property_in_char_range(
            neovm_edit::buffer::CharRange::from_usize(1, 3),
            face,
            bold,
        ));
        neovm_value::value::set_string_text_properties_table_for_value(source, properties);
        let result = call(context, vec![source, Value::fixnum(1), Value::fixnum(3)]).unwrap();
        assert_eq!(result.as_lisp_string().unwrap().as_bytes(), b"bc");
        let properties = neovm_value::value::get_string_text_properties_table_for_value(result)
            .expect("substring copies string properties");
        let intervals = properties.intervals_snapshot();
        assert_eq!(intervals.len(), 1);
        assert_eq!((intervals[0].start, intervals[0].end), (0, 2));
        assert_eq!(intervals[0].properties.get(&face), Some(&bold));
        let copied = call(context, vec![source]).unwrap();
        assert!(!neovm_value::value::eq_value(&copied, &source));
        assert_eq!(copied.as_lisp_string().unwrap().as_bytes(), b"abcd");

        let error = call(context, vec![source, Value::fixnum(2), Value::fixnum(1)])
            .expect_err("substring rejects reversed bounds");
        let FlowRef::Signal(signal) = error.kind() else {
            panic!("bounds error is a signal");
        };
        assert_eq!(
            signal.symbol,
            neovm_value::intern::intern("args-out-of-range")
        );
        assert_eq!(
            signal.data,
            vec![source, Value::fixnum(2), Value::fixnum(1)]
        );
    }

    #[test]
    fn unit_number_to_string_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::strings::NUMBER_TO_STRING_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        let expected = NUMBER_TO_STRING_SUBR;
        let actual =
            strings_family_subr("number-to-string").expect("real unit number-to-string descriptor");
        assert_eq!(actual.name(), expected.name());
        assert_eq!(expected.name(), "number-to-string");
        assert_eq!(actual.name(), "number-to-string");
        assert_eq!(actual.arity(), expected.arity());
        assert_eq!(actual.arity(), SubrArity::new(1, Some(1)));
        assert_eq!(actual.dispatch_kind(), expected.dispatch_kind());
        assert!(actual.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(actual.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(actual.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(actual.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(actual.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let Some(SubrFn::Many(expected_fn)) = expected.function() else {
            panic!("ContextVec ABI");
        };
        let Some(SubrFn::Many(actual_fn)) = actual.function() else {
            panic!("unit ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let entry = crate::emacs_core::eval::lookup_global_subr_entry(neovm_value::intern::intern(
            "number-to-string",
        ))
        .expect("registered unit number-to-string");
        let Some(SubrFn::Many(registered_fn)) = entry.function else {
            panic!("registered ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(registered_fn, expected_fn));
        assert_eq!(
            (entry.min_args, entry.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(entry.dispatch_kind, expected.dispatch_kind());
        assert!(entry.interactive_spec.is_none());
        let id = neovm_value::intern::intern(expected.name());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("number-to-string", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        let result = registered_fn(&mut context, vec![Value::fixnum(17)]).unwrap();
        assert_eq!(result.as_lisp_string().unwrap().as_bytes(), b"17");
    }

    #[test]
    fn unit_number_to_string_reaches_numeric_and_formatting_body() {
        use neovm_value::error::FlowRef;
        let mut context = Context::new(unit_runtime());
        for (source, expected) in [
            ("(number-to-string -42)", "-42"),
            ("(number-to-string 1.25)", "1.25"),
            (
                "(number-to-string 18446744073709551616)",
                "18446744073709551616",
            ),
            (
                "(let ((float-output-format \"%.2f\")) (number-to-string 1.23456789))",
                "1.23",
            ),
            (
                "(let ((float-output-format \"%.99f\")) (number-to-string 1.25))",
                "1.25",
            ),
        ] {
            let result = context.eval_str(source).expect(source);
            let string = result.as_lisp_string().expect("number-to-string result");
            assert_eq!(string.as_bytes(), expected.as_bytes());
            assert!(!string.is_multibyte());
        }
        let error = context
            .eval_str("(number-to-string nil)")
            .expect_err("number-to-string rejects a non-number");
        let error = neovm_value::error::flow_from_eval_error(error);
        let FlowRef::Signal(signal) = error.kind() else {
            panic!("number-to-string wrong type is a signal");
        };
        assert_eq!(
            signal.symbol,
            neovm_value::intern::intern("wrong-type-argument")
        );
        assert_eq!(signal.data, vec![Value::symbol("numberp"), Value::NIL]);
    }

    #[test]
    fn unit_string_to_multibyte_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::strings::STRING_TO_MULTIBYTE_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_value::heap_types::LispString;
        let expected = STRING_TO_MULTIBYTE_SUBR;
        let actual = strings_family_subr("string-to-multibyte")
            .expect("real unit string-to-multibyte descriptor");
        assert_eq!(actual.name(), expected.name());
        assert_eq!(expected.name(), "string-to-multibyte");
        assert_eq!(actual.name(), "string-to-multibyte");
        assert_eq!(actual.arity(), expected.arity());
        assert_eq!(actual.arity(), SubrArity::new(1, Some(1)));
        assert_eq!(actual.dispatch_kind(), expected.dispatch_kind());
        assert!(actual.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(actual.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(actual.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(actual.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert_eq!(actual.command_default(), CommandDefault::Enabled);
        assert!(actual.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let Some(SubrFn::Many(expected_fn)) = expected.function() else {
            panic!("ContextVec ABI");
        };
        let Some(SubrFn::Many(actual_fn)) = actual.function() else {
            panic!("unit ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let entry = crate::emacs_core::eval::lookup_global_subr_entry(neovm_value::intern::intern(
            "string-to-multibyte",
        ))
        .expect("registered unit string-to-multibyte");
        let Some(SubrFn::Many(registered_fn)) = entry.function else {
            panic!("registered ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(registered_fn, expected_fn));
        assert_eq!(
            (entry.min_args, entry.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(entry.dispatch_kind, expected.dispatch_kind());
        assert!(entry.interactive_spec.is_none());
        let id = neovm_value::intern::intern(expected.name());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("string-to-multibyte", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );

        let unicode = Value::string("λ🙂");
        let unchanged = registered_fn(&mut context, vec![unicode]).unwrap();
        assert_eq!(unchanged.bits(), unicode.bits());
        let byte_cases: [(&[u8], &[u8]); 4] = [
            (b"", b""),
            (b"ASCII", b"ASCII"),
            (&[0x80, 0xff], &[0xc0, 0x80, 0xc1, 0xbf]),
            (&[0xc3, 0xa9], &[0xc1, 0x83, 0xc0, 0xa9]),
        ];
        for (bytes, expected_bytes) in byte_cases {
            let input = Value::heap_string(LispString::from_unibyte_slice(bytes));
            let converted = registered_fn(&mut context, vec![input]).unwrap();
            assert_ne!(converted.bits(), input.bits());
            let string = converted.as_lisp_string().unwrap();
            assert!(string.is_multibyte());
            assert_eq!(string.as_bytes(), expected_bytes);
        }
    }

    #[test]
    fn unit_base64_encode_string_uses_canonical_registered_entry() {
        use crate::emacs_core::builtins::strings::BASE64_ENCODE_STRING_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity};

        let expected = BASE64_ENCODE_STRING_SUBR;
        let bound = strings_family_subr("base64-encode-string").expect("unit base64 descriptor");
        assert_eq!(expected.name(), "base64-encode-string");
        assert_eq!(expected.arity(), SubrArity::new(1, Some(2)));
        assert_eq!(bound.name(), expected.name());
        assert_eq!(bound.arity(), expected.arity());
        assert_eq!(bound.dispatch_kind(), expected.dispatch_kind());
        assert!(bound.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(bound.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(bound.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(bound.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let (Some(SubrFn::Many(expected_fn)), Some(SubrFn::Many(bound_fn))) =
            (expected.function(), bound.function())
        else {
            panic!("base64-encode-string retains ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(bound_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let id = neovm_value::intern::intern("base64-encode-string");
        let actual = crate::emacs_core::eval::lookup_global_subr_entry(id)
            .expect("registered unit base64-encode-string");
        let Some(SubrFn::Many(actual_fn)) = actual.function else {
            panic!("registered ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!((actual.min_args, actual.max_args), (1, Some(2)));
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(
            crate::emacs_core::subr::no_eval_policy(id),
            expected.no_eval_policy()
        );
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("base64-encode-string", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        let result = actual_fn(&mut context, vec![Value::string("abc"), Value::T])
            .expect("unit base64 body");
        assert_eq!(crate::emacs_core::print::print_value(&result), r#""YWJj""#);
    }

    /// Symbol and closure subrs whose bodies live in this crate. The unit
    /// runtime binds the same entry shape production registers in `subrs.rs`.
    fn symbols_family_subr(name: &str) -> Option<crate::emacs_core::subr::SubrSpec> {
        use crate::emacs_core::builtins::{
            builtin_make_byte_code, builtin_make_closure, builtin_obarray_make, builtin_record,
        };
        use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
        use neovm_value::error::EvalResult;
        use neovm_value::value::Value;

        fn bind_make_byte_code(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_make_byte_code(args)
        }
        fn bind_make_closure(_ctx: &mut Context, args: &[Value]) -> EvalResult {
            builtin_make_closure(args)
        }
        fn bind_record(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_record(args)
        }
        fn bind_obarray_make(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_obarray_make(args)
        }

        Some(match name {
            "make-byte-code" => SubrSpec::new(
                "make-byte-code",
                NativeFn::ContextVec(bind_make_byte_code),
                SubrArity::new(4, None),
            ),
            "make-closure" => SubrSpec::new(
                "make-closure",
                NativeFn::ContextSlice(bind_make_closure),
                SubrArity::new(1, None),
            ),
            "record" => SubrSpec::new(
                "record",
                NativeFn::ContextVec(bind_record),
                SubrArity::new(1, None),
            ),
            "obarray-make" => SubrSpec::new(
                "obarray-make",
                NativeFn::ContextVec(bind_obarray_make),
                SubrArity::new(0, Some(1)),
            ),
            _ => return None,
        })
    }

    /// Arithmetic subrs whose bodies live in this crate. The unit runtime
    /// binds the same entry shape production registers in `subrs.rs`.
    fn arithmetic_family_subr(name: &str) -> Option<crate::emacs_core::subr::SubrSpec> {
        use crate::emacs_core::builtins::{
            builtin_ash_slice, builtin_div, builtin_expt, builtin_float, builtin_logand_slice,
            builtin_mul,
        };
        use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
        use neovm_value::error::EvalResult;
        use neovm_value::value::Value;

        fn bind_mul(_ctx: &mut Context, args: &[Value]) -> EvalResult {
            builtin_mul(args)
        }
        fn bind_div(_ctx: &mut Context, args: &[Value]) -> EvalResult {
            builtin_div(args)
        }
        fn bind_expt(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_expt(args)
        }
        fn bind_logand(_ctx: &mut Context, args: &[Value]) -> EvalResult {
            builtin_logand_slice(args)
        }
        fn bind_ash(_ctx: &mut Context, args: &[Value]) -> EvalResult {
            builtin_ash_slice(args)
        }
        fn bind_float(_ctx: &mut Context, args: &[Value]) -> EvalResult {
            builtin_float(args)
        }

        Some(match name {
            "*" => SubrSpec::new(
                "*",
                NativeFn::ContextSlice(bind_mul),
                SubrArity::new(0, None),
            ),
            "/" => SubrSpec::new(
                "/",
                NativeFn::ContextSlice(bind_div),
                SubrArity::new(1, None),
            ),
            "expt" => SubrSpec::new(
                "expt",
                NativeFn::ContextVec(bind_expt),
                SubrArity::new(2, Some(2)),
            ),
            "logand" => SubrSpec::new(
                "logand",
                NativeFn::ContextSlice(bind_logand),
                SubrArity::new(0, None),
            ),
            "ash" => SubrSpec::new(
                "ash",
                NativeFn::ContextSlice(bind_ash),
                SubrArity::new(2, Some(2)),
            ),
            "float" => SubrSpec::new(
                "float",
                NativeFn::ContextSlice(bind_float),
                SubrArity::new(1, Some(1)),
            ),
            _ => return None,
        })
    }

    #[test]
    fn unit_buffer_line_statistics_uses_canonical_registered_entry() {
        use crate::emacs_core::builtins::buffer_subrs::BUFFER_LINE_STATISTICS_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity};

        let expected = BUFFER_LINE_STATISTICS_SUBR;
        let bound =
            buffer_family_subr("buffer-line-statistics").expect("unit statistics descriptor");
        assert_eq!(expected.name(), "buffer-line-statistics");
        assert_eq!(expected.arity(), SubrArity::new(0, Some(1)));
        assert_eq!(bound.name(), expected.name());
        assert_eq!(bound.arity(), expected.arity());
        assert_eq!(bound.dispatch_kind(), expected.dispatch_kind());
        assert!(bound.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(bound.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(bound.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(bound.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let (Some(SubrFn::Many(expected_fn)), Some(SubrFn::Many(bound_fn))) =
            (expected.function(), bound.function())
        else {
            panic!("buffer-line-statistics retains ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(bound_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let id = neovm_value::intern::intern("buffer-line-statistics");
        let actual = crate::emacs_core::eval::lookup_global_subr_entry(id)
            .expect("registered unit buffer-line-statistics");
        let Some(SubrFn::Many(actual_fn)) = actual.function else {
            panic!("registered ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!((actual.min_args, actual.max_args), (0, Some(1)));
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert_eq!(
            crate::emacs_core::subr::no_eval_policy(id),
            expected.no_eval_policy()
        );
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("buffer-line-statistics", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        context
            .eval_str("(progn (erase-buffer) (insert \"a\\nbb\"))")
            .expect("statistics fixture");
        for args in [vec![], vec![Value::NIL]] {
            let result = actual_fn(&mut context, args).expect("unit statistics body");
            assert_eq!(crate::emacs_core::print::print_value(&result), "(2 2 1.5)");
        }
    }

    /// Buffer subrs whose bodies live in `neovm-edit`. The unit runtime
    /// binds the same entry shape production registers in `subrs.rs`.
    fn buffer_family_subr(name: &str) -> Option<crate::emacs_core::subr::SubrSpec> {
        use crate::emacs_core::builtins::goto_char_interactive_spec;
        use crate::emacs_core::eval::interactive_registry::{
            BuiltinInteractiveSpec, FORWARD_CHAR_INTERACTIVE_SPEC, WIDEN_INTERACTIVE_SPEC,
        };
        use crate::emacs_core::subr::{FixedMin1, FixedMin2, NativeFn, SubrArity, SubrSpec};
        use neovm_edit::emacs_core::buffer::{
            builtin_char_after_1, builtin_current_buffer_0, builtin_get_buffer,
            builtin_get_buffer_create, builtin_get_file_buffer, builtin_goto_char_1,
            builtin_insert, builtin_insert_byte, builtin_kill_all_local_variables,
            builtin_narrow_to_region_2, builtin_ntake, builtin_point_0, builtin_point_max_0,
            builtin_point_min_0, builtin_set_buffer_1, builtin_widen_0,
        };
        use neovm_edit::emacs_core::navigation::{builtin_bolp_0, builtin_forward_char_1};
        use neovm_value::error::EvalResult;
        use neovm_value::value::Value;

        fn bind_get_buffer_create(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_get_buffer_create(ctx, args)
        }
        fn bind_get_buffer(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_get_buffer(&mut ctx.edit.buffers, args)
        }
        fn bind_get_file_buffer(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_get_file_buffer(ctx, args)
        }
        fn bind_current_buffer(ctx: &mut Context) -> EvalResult {
            builtin_current_buffer_0(&mut ctx.edit.buffers)
        }
        fn bind_set_buffer(ctx: &mut Context, arg: Value) -> EvalResult {
            builtin_set_buffer_1(ctx, arg)
        }
        fn bind_char_after(ctx: &mut Context, arg: Value) -> EvalResult {
            builtin_char_after_1(&mut ctx.edit.buffers, arg)
        }
        fn bind_bolp(ctx: &mut Context) -> EvalResult {
            builtin_bolp_0(&ctx.edit.buffers)
        }
        fn bind_point(ctx: &mut Context) -> EvalResult {
            builtin_point_0(&mut ctx.edit.buffers)
        }
        fn bind_point_min(ctx: &mut Context) -> EvalResult {
            builtin_point_min_0(&mut ctx.edit.buffers)
        }
        fn bind_point_max(ctx: &mut Context) -> EvalResult {
            builtin_point_max_0(&mut ctx.edit.buffers)
        }
        fn bind_goto_char(ctx: &mut Context, arg: Value) -> EvalResult {
            builtin_goto_char_1(ctx, arg)
        }
        fn bind_insert(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_insert(ctx, args)
        }
        fn bind_insert_byte(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_insert_byte(ctx, args)
        }
        fn bind_kill_all_local_variables(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_kill_all_local_variables(ctx, args)
        }
        fn bind_narrow_to_region(ctx: &mut Context, start: Value, end: Value) -> EvalResult {
            builtin_narrow_to_region_2(ctx, start, end)
        }
        fn bind_ntake(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
            builtin_ntake(args)
        }

        Some(match name {
            "make-indirect-buffer" => {
                crate::emacs_core::builtins::misc_eval::MAKE_INDIRECT_BUFFER_SUBR
            }
            "bufferp" => crate::emacs_core::builtins::types::BUFFERP_SUBR,
            "buffer-line-statistics" => {
                crate::emacs_core::builtins::buffer_subrs::BUFFER_LINE_STATISTICS_SUBR
            }
            "get-buffer-create" => SubrSpec::new(
                "get-buffer-create",
                NativeFn::ContextVec(bind_get_buffer_create),
                SubrArity::new(1, Some(2)),
            ),
            "get-buffer" => SubrSpec::new(
                "get-buffer",
                NativeFn::ContextVec(bind_get_buffer),
                SubrArity::new(1, Some(1)),
            ),
            "get-file-buffer" => SubrSpec::new(
                "get-file-buffer",
                NativeFn::ContextVec(bind_get_file_buffer),
                SubrArity::new(1, Some(1)),
            ),
            "current-buffer" => SubrSpec::fixed0("current-buffer", bind_current_buffer),
            "set-buffer" => SubrSpec::fixed1("set-buffer", bind_set_buffer, FixedMin1::One),
            "char-after" => SubrSpec::fixed1("char-after", bind_char_after, FixedMin1::Zero),
            "bolp" => SubrSpec::fixed0("bolp", bind_bolp),
            "widen" => {
                SubrSpec::fixed0("widen", builtin_widen_0).interactive(WIDEN_INTERACTIVE_SPEC)
            }
            "point" => SubrSpec::fixed0("point", bind_point),
            "forward-char" => {
                SubrSpec::fixed1("forward-char", builtin_forward_char_1, FixedMin1::Zero)
                    .interactive(FORWARD_CHAR_INTERACTIVE_SPEC)
            }
            "point-min" => SubrSpec::fixed0("point-min", bind_point_min),
            "point-max" => SubrSpec::fixed0("point-max", bind_point_max),
            "goto-char" => SubrSpec::fixed1("goto-char", bind_goto_char, FixedMin1::One)
                .interactive(BuiltinInteractiveSpec::Form(goto_char_interactive_spec)),
            "insert" => SubrSpec::new(
                "insert",
                NativeFn::ContextVec(bind_insert),
                SubrArity::new(0, None),
            ),
            "insert-byte" => SubrSpec::new(
                "insert-byte",
                NativeFn::ContextVec(bind_insert_byte),
                SubrArity::new(2, Some(3)),
            ),
            "kill-all-local-variables" => SubrSpec::new(
                "kill-all-local-variables",
                NativeFn::ContextVec(bind_kill_all_local_variables),
                SubrArity::new(0, Some(1)),
            )
            .requires_eval_state(),
            "narrow-to-region" => {
                SubrSpec::fixed2("narrow-to-region", bind_narrow_to_region, FixedMin2::Two)
                    .interactive(BuiltinInteractiveSpec::String("r"))
            }
            "ntake" => SubrSpec::new(
                "ntake",
                NativeFn::ContextVec(bind_ntake),
                SubrArity::new(2, Some(2)),
            ),
            _ => return None,
        })
    }

    #[test]
    fn unit_make_indirect_buffer_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::misc_eval::MAKE_INDIRECT_BUFFER_SUBR;
        use crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        use neovm_value::intern::intern;
        use neovm_value::value::Value;
        let mut context = Context::new(unit_runtime());
        let expected = MAKE_INDIRECT_BUFFER_SUBR;
        let selected =
            buffer_family_subr("make-indirect-buffer").expect("real unit indirect descriptor");
        let id = intern("make-indirect-buffer");
        let actual = crate::emacs_core::eval::lookup_global_subr_entry(id)
            .expect("installed indirect descriptor");
        let (
            Some(SubrFn::Many(expected_fn)),
            Some(SubrFn::Many(selected_fn)),
            Some(SubrFn::Many(actual_fn)),
        ) = (expected.function(), selected.function(), actual.function)
        else {
            panic!("make-indirect-buffer retains ContextVec");
        };
        assert!(std::ptr::fn_addr_eq(selected_fn, expected_fn));
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!(expected.name(), "make-indirect-buffer");
        assert_eq!(selected.name(), expected.name());
        assert_eq!(expected.arity(), SubrArity::new(2, Some(4)));
        assert_eq!(selected.arity(), expected.arity());
        assert_eq!((actual.min_args, actual.max_args), (2, Some(4)));
        assert_eq!(selected.dispatch_kind(), expected.dispatch_kind());
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        let (
            Some(BuiltinInteractiveSpec::String(expected_prompt)),
            Some(BuiltinInteractiveSpec::String(selected_prompt)),
            Some(BuiltinInteractiveSpec::String(actual_prompt)),
        ) = (
            expected.interactive_spec(),
            selected.interactive_spec(),
            actual.interactive_spec,
        )
        else {
            panic!("indirect descriptor retains its String interactive spec");
        };
        assert_eq!(
            expected_prompt,
            "bMake indirect buffer (to buffer): \nBName of indirect buffer: "
        );
        assert_eq!(selected_prompt, expected_prompt);
        assert_eq!(actual_prompt, expected_prompt);
        assert_eq!(selected.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert_eq!(expected.no_eval_policy(), NoEvalPolicy::RequiresEvalState);
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert_eq!(selected.command_default(), expected.command_default());
        assert!(
            context
                .obarray_view()
                .get_property("make-indirect-buffer", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        assert!(expected.leaf_spec().is_none());
        assert!(selected.leaf_spec().is_none());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        let base_id = context
            .buffer_manager_mut()
            .create_buffer("*libeval-indirect-meta-base*");
        let result = actual_fn(
            &mut context,
            vec![
                Value::make_buffer(base_id),
                Value::string("*libeval-indirect-meta-child*"),
                Value::NIL,
                Value::T,
            ],
        )
        .unwrap();
        assert!(result.is_buffer());
    }

    #[test]
    fn unit_make_indirect_buffer_runs_registered_shared_state_and_hooks() {
        let mut runtime = Context::new(unit_runtime());
        let context = &mut runtime;
        let call = |context: &mut Context, args: Vec<neovm_value::value::Value>| {
            context.apply(
                neovm_value::value::Value::symbol("make-indirect-buffer"),
                args,
            )
        };
        use neovm_edit::emacs_core::buffer::{
            builtin_buffer_base_buffer, builtin_goto_char_1, builtin_point_0, builtin_set_buffer_1,
        };
        use neovm_value::error::FlowRef;
        use neovm_value::value::Value;
        let saved_current = context
            .buffer_manager()
            .current_buffer_id()
            .expect("current buffer");
        let base_id = context
            .buffer_manager_mut()
            .create_buffer("*libeval-indirect-base*");
        let base = Value::make_buffer(base_id);
        builtin_set_buffer_1(context, base).unwrap();
        context
            .buffer_manager_mut()
            .insert_into_buffer(base_id, "abcd")
            .expect("base text");
        builtin_goto_char_1(context, Value::fixnum(2)).unwrap();
        let indirect = call(
            context,
            vec![
                base,
                Value::string("*libeval-indirect-child*"),
                Value::NIL,
                Value::T,
            ],
        )
        .unwrap();
        let indirect_id = indirect.as_buffer_id().expect("indirect buffer result");
        assert_eq!(context.buffer_manager().current_buffer_id(), Some(base_id));
        assert_eq!(
            builtin_buffer_base_buffer(context.buffer_manager_mut(), vec![indirect]).unwrap(),
            base
        );
        assert!(
            context
                .buffer_manager()
                .get(base_id)
                .unwrap()
                .shares_text_storage_with(context.buffer_manager().get(indirect_id).unwrap(),)
        );
        builtin_set_buffer_1(context, indirect).unwrap();
        builtin_goto_char_1(context, Value::fixnum(4)).unwrap();
        builtin_set_buffer_1(context, base).unwrap();
        assert_eq!(
            builtin_point_0(context.buffer_manager_mut()).unwrap(),
            Value::fixnum(2)
        );
        builtin_goto_char_1(context, Value::fixnum(1)).unwrap();
        context
            .buffer_manager_mut()
            .insert_into_buffer(base_id, "zz")
            .expect("shared mutation");
        assert_eq!(
            context
                .buffer_manager()
                .get(indirect_id)
                .unwrap()
                .buffer_string(),
            "zzabcd"
        );
        let second = call(
            context,
            vec![
                indirect,
                Value::string("*libeval-indirect-second*"),
                Value::NIL,
                Value::T,
            ],
        )
        .unwrap();
        assert_eq!(
            builtin_buffer_base_buffer(context.buffer_manager_mut(), vec![second]).unwrap(),
            base
        );

        context
            .eval_str("(setq libeval-indirect-clone-current nil libeval-indirect-list-ran nil)")
            .unwrap();
        let cloned = context
            .eval_str(
                r#"(let ((clone-indirect-buffer-hook
                 (list (lambda () (setq libeval-indirect-clone-current (current-buffer)))))
                (buffer-list-update-hook
                 (list (lambda () (setq libeval-indirect-list-ran t)))))
             (make-indirect-buffer "*libeval-indirect-base*" "*libeval-indirect-clone*" t t))"#,
            )
            .unwrap();
        assert_eq!(
            context.eval_str("libeval-indirect-clone-current").unwrap(),
            cloned
        );
        assert_eq!(
            context.eval_str("libeval-indirect-list-ran").unwrap(),
            Value::NIL
        );
        assert_eq!(context.buffer_manager().current_buffer_id(), Some(base_id));
        context.eval_str(r#"(let ((buffer-list-update-hook
                 (list (lambda () (setq libeval-indirect-list-ran t)))))
             (make-indirect-buffer "*libeval-indirect-base*" "*libeval-indirect-listed*" nil nil))"#).unwrap();
        assert_eq!(
            context.eval_str("libeval-indirect-list-ran").unwrap(),
            Value::T
        );
        assert_eq!(context.buffer_manager().current_buffer_id(), Some(base_id));

        for name in ["", "*libeval-indirect-child*"] {
            let error = call(
                context,
                vec![base, Value::string(name), Value::NIL, Value::T],
            )
            .expect_err("invalid name");
            let FlowRef::Signal(signal) = error.kind() else {
                panic!("name error is a signal");
            };
            assert_eq!(signal.symbol, neovm_value::intern::intern("error"));
        }
        builtin_set_buffer_1(context, Value::make_buffer(saved_current)).unwrap();
    }

    #[test]
    fn unit_bufferp_uses_canonical_descriptor_and_registered_entry() {
        use crate::emacs_core::builtins::types::BUFFERP_SUBR;
        use crate::emacs_core::eval::subr_abi::SubrFn;
        use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
        let expected = BUFFERP_SUBR;
        let actual = buffer_family_subr("bufferp").expect("real unit bufferp descriptor");
        assert_eq!(actual.name(), expected.name());
        assert_eq!(expected.name(), "bufferp");
        assert_eq!(actual.arity(), expected.arity());
        assert_eq!(actual.arity(), SubrArity::new(1, Some(1)));
        assert_eq!(actual.dispatch_kind(), expected.dispatch_kind());
        assert!(actual.interactive_spec().is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(actual.no_eval_policy(), expected.no_eval_policy());
        assert_eq!(actual.no_eval_policy(), NoEvalPolicy::Native);
        assert_eq!(actual.command_default(), expected.command_default());
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(actual.leaf_spec().is_none());
        assert!(expected.leaf_spec().is_none());
        let Some(SubrFn::Many(expected_fn)) = expected.function() else {
            panic!("ContextVec ABI");
        };
        let Some(SubrFn::Many(actual_fn)) = actual.function() else {
            panic!("unit ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));

        let mut context = Context::new(unit_runtime());
        let entry = crate::emacs_core::eval::lookup_global_subr_entry(neovm_value::intern::intern(
            "bufferp",
        ))
        .expect("registered unit bufferp");
        let Some(SubrFn::Many(registered_fn)) = entry.function else {
            panic!("registered ContextVec ABI");
        };
        assert!(std::ptr::fn_addr_eq(registered_fn, expected_fn));
        assert_eq!(
            (entry.min_args, entry.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(entry.dispatch_kind, expected.dispatch_kind());
        assert!(entry.interactive_spec.is_none());
        let id = neovm_value::intern::intern(expected.name());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        assert!(
            context
                .obarray_view()
                .get_property("bufferp", "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        assert_eq!(
            context
                .eval_str(
                    "(and (bufferp (current-buffer)) (null (bufferp nil)) (null (bufferp 'bufferp)))"
                )
                .unwrap(),
            neovm_value::value::Value::T
        );
    }

    /// The one cfg(test) unit runtime (H5a). The proof is minted only by the
    /// production publication entry, after the full set is installed, and
    /// cached: every constructor switch shares this one proof.
    pub(crate) fn unit_runtime() -> EvalHooksInstalled {
        static PROOF: OnceLock<EvalHooksInstalled> = OnceLock::new();
        *PROOF.get_or_init(|| {
            install_eval_hooks(&SET).expect("the eval unit hook set publishes at first use")
        })
    }

    /// Drift-gate views over the compiled registration tables (H3/H3b): the
    /// checked-in snapshots and these tables must agree row for row.
    pub(crate) fn upper_subrs_for_snapshot_test() -> Vec<(&'static str, u16, Option<u16>)> {
        UPPER_SUBRS
            .iter()
            .map(|row| (row.0, row.1, row.2))
            .collect()
    }

    pub(crate) fn upper_bootstrap_vars_for_snapshot_test() -> Vec<(&'static str, String)> {
        UPPER_BOOTSTRAP_VARS
            .iter()
            .map(|(name, default)| (*name, default.snapshot_label()))
            .collect()
    }
}

#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use unit_runtime::unit_runtime;
#[cfg(test)]
pub(crate) use unit_runtime::{
    auto_save_slot_calls_for_test, reset_auto_save_slot_calls_for_test, with_unit_os_signal_hooks,
    with_unit_tty_emergency_escape_hook,
};

/// Enter an explicitly context-free evaluator unit fixture.
///
/// Arm the existing per-thread fallback heap permission and publish the unit
/// lifecycle/input hook sets. Both initializers are idempotent; publication
/// is cached in `unit_runtime`'s `OnceLock`. This evaluates no Lisp and does
/// not allocate a heap until the fixture needs one. The returned proof records
/// permanent process publication, so dropping it does not undo initialization.
/// Keep this entry under `cfg(test)`: core's `test-support` dependency build
/// must retain its production hook set, and other consumers remain unarmed.
#[cfg(test)]
pub(crate) fn unit_harness() -> crate::emacs_core::eval::hooks_proof::EvalHooksInstalled {
    init_test_tracing();
    unit_runtime::unit_runtime()
}

/// Drift gate for the H3/H3b snapshots (peer r2 (d)): the checked-in TSVs,
/// the generated registration source and the compiled tables must agree row
/// for row. Same parser as `cargo xtask upper-snapshots`.
#[cfg(test)]
mod snapshot_consistency {
    use crate::host_cfg::HostCfgClass;
    use crate::upper_snapshots_build_support as generator;

    use super::unit_runtime::{
        upper_bootstrap_vars_for_snapshot_test, upper_subrs_for_snapshot_test,
    };

    const SUBRS_SOURCE: &str = include_str!("upper_subrs.generated.rs");
    const BOOTSTRAP_SOURCE: &str = include_str!("upper_bootstrap_vars.generated.rs");
    const SUBRS_SNAPSHOT: &str = include_str!("upper_subrs.snapshot.tsv");
    const BOOTSTRAP_SNAPSHOT: &str = include_str!("upper_bootstrap_vars.snapshot.tsv");

    #[test]
    fn the_snapshots_match_the_generated_source_and_the_compiled_tables() {
        let rows = generator::parse_upper_subrs(SUBRS_SOURCE).expect("generated upper subrs");
        assert_eq!(
            generator::render_upper_subrs(&rows),
            SUBRS_SNAPSHOT,
            "upper_subrs.snapshot.tsv is stale; run `cargo xtask upper-snapshots`"
        );
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let bootstrap = generator::parse_bootstrap_binders(&repo_root)
            .expect("the four production bootstrap binders");
        assert_eq!(
            generator::render_bootstrap_vars(&bootstrap),
            BOOTSTRAP_SNAPSHOT,
            "upper_bootstrap_vars.snapshot.tsv is stale; run `cargo xtask upper-snapshots`"
        );
        assert_eq!(
            generator::render_bootstrap_source(&bootstrap).expect("render the bootstrap source"),
            BOOTSTRAP_SOURCE,
            "upper_bootstrap_vars.generated.rs is stale; run `cargo xtask upper-snapshots`"
        );

        // Compiled stand-ins are the host-active rows plus the eval-owned
        // feature classes, which are compiled in every build. Registration
        // still follows is_active. Order is the snapshot order.
        let compiled = upper_subrs_for_snapshot_test();
        let present: Vec<_> = rows
            .iter()
            .filter(|row| {
                let class = HostCfgClass::from_label(&row.cfg).expect("snapshot cfg label");
                class.is_active() || class.standin_ignores_feature_cfg()
            })
            .collect();
        assert_eq!(present.len(), compiled.len());
        for (row, compiled) in present.iter().zip(compiled.iter()) {
            assert_eq!(
                (row.name.as_str(), row.min, row.max),
                (compiled.0, compiled.1, compiled.2),
                "compiled registration order/arity diverges from the snapshot"
            );
        }
        let active_bootstrap: Vec<(&str, String)> = bootstrap
            .iter()
            .filter(|row| {
                HostCfgClass::from_label(&row.cfg)
                    .expect("snapshot cfg label")
                    .is_active()
            })
            .map(|row| (row.name.as_str(), row.default.label()))
            .collect();
        assert_eq!(
            active_bootstrap,
            upper_bootstrap_vars_for_snapshot_test(),
            "the compiled bootstrap table diverges from the binder-derived snapshot"
        );
    }
}

/// Host-cfg regressions for the shared build-script probe (lead ruling
/// 04:01Z). On a host that links the library, the cfg-gated production
/// behavior must actually engage; on one that does not, the absent policy
/// must stay. The cross-crate red-before guard is the HOST_CFG agreement test;
/// these pin the evaluator-owned consequences.
#[cfg(test)]
mod host_cfg_regressions {
    use crate::emacs_core::eval::Context;

    const DBUS_COUPLED_VARIABLES: [&str; 9] = [
        "dbus-compiled-version",
        "dbus-debug",
        "dbus-message-type-error",
        "dbus-message-type-invalid",
        "dbus-message-type-method-call",
        "dbus-message-type-method-return",
        "dbus-message-type-signal",
        "dbus-registered-objects-table",
        "dbus-runtime-version",
    ];

    fn eval(form: &str) -> bool {
        let mut context = Context::new(crate::test_utils::unit_runtime());
        context.eval_str(form).expect(form).is_truthy()
    }

    fn coupled_dbus_rows() -> Vec<&'static str> {
        crate::emacs_core::provide_coupled_vars::PROVIDE_COUPLED_VARIABLES
            .iter()
            .map(|row| row.name)
            .filter(|name| name.starts_with("dbus-"))
            .collect()
    }

    #[cfg(neomacs_have_lcms2)]
    #[test]
    fn the_unit_runtime_registers_the_lcms_batch() {
        assert!(eval("(fboundp 'lcms-cie-de2000)"));
        assert!(eval("(fboundp 'lcms2-available-p)"));
    }

    #[cfg(not(neomacs_have_lcms2))]
    #[test]
    fn the_lcms_batch_stays_absent_without_the_library() {
        assert!(!eval("(fboundp 'lcms-cie-de2000)"));
    }

    #[cfg(neomacs_have_dbus)]
    #[test]
    fn the_dbus_event_is_live_and_the_absent_policy_yields_to_dbusbind() {
        assert!(eval("(memq 'dbus-event while-no-input-ignore-events)"));
        assert_eq!(
            coupled_dbus_rows(),
            Vec::<&str>::new(),
            "dbusbind binds these on a dbus host; the evaluator must not claim them absent"
        );
    }

    #[cfg(not(neomacs_have_dbus))]
    #[test]
    fn the_dbus_variables_carry_the_absent_policy_without_the_library() {
        assert!(!eval("(memq 'dbus-event while-no-input-ignore-events)"));
        let mut rows = coupled_dbus_rows();
        rows.sort_unstable();
        assert_eq!(rows, DBUS_COUPLED_VARIABLES);
    }
}

/// Structural guard for the canonical production registration plan.
///
/// The first assertion pins both artifacts to what the committed generator
/// derives from the live core manifest and batch sources. The rest re-derives
/// the plan's invariants from the checked-in text on its own, so a corrupted
/// or hand-edited artifact cannot pass merely because the generator was not
/// rerun.
#[cfg(test)]
mod plan_consistency {
    use crate::canonical_subr_plan_build_support as generator;

    const NAMES: &str = include_str!("canonical_subr_names.tsv");
    const PLAN: &str = include_str!("canonical_subr_step_plan.tsv");
    const SNAPSHOT: &str = include_str!("upper_subrs.snapshot.tsv");

    struct NameRow {
        name: String,
        min: u16,
        max: Option<u16>,
        layer: String,
        cfg: String,
    }

    struct Step {
        kind: String,
        id: String,
        layer: String,
        first: usize,
        count: usize,
        marker: String,
    }

    fn parse_names(text: &str) -> Vec<NameRow> {
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some("name\tmin\tmax\tlayer\tcfg"),
            "canonical_subr_names.tsv header"
        );
        lines
            .map(|line| {
                let fields: Vec<&str> = line.split('\t').collect();
                assert_eq!(fields.len(), 5, "malformed names row: {line}");
                NameRow {
                    name: fields[0].to_owned(),
                    min: fields[1].parse().expect("names min"),
                    max: if fields[2] == "-" {
                        None
                    } else {
                        Some(fields[2].parse().expect("names max"))
                    },
                    layer: fields[3].to_owned(),
                    cfg: fields[4].to_owned(),
                }
            })
            .collect()
    }

    fn parse_plan(text: &str) -> Vec<Step> {
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some("step\tkind\tid\tlayer\tfirst\tcount\tmarker"),
            "canonical_subr_step_plan.tsv header"
        );
        lines
            .enumerate()
            .map(|(index, line)| {
                let fields: Vec<&str> = line.split('\t').collect();
                assert_eq!(fields.len(), 7, "malformed plan row: {line}");
                assert_eq!(
                    fields[0].parse::<usize>().expect("step number"),
                    index + 1,
                    "plan step numbers are not consecutive"
                );
                Step {
                    kind: fields[1].to_owned(),
                    id: fields[2].to_owned(),
                    layer: fields[3].to_owned(),
                    first: fields[4].parse().expect("step first"),
                    count: fields[5].parse().expect("step count"),
                    marker: fields[6].to_owned(),
                }
            })
            .collect()
    }

    #[test]
    fn the_canonical_plan_matches_the_sources_and_is_a_covering_partition() {
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let (names_rendered, plan_rendered) =
            generator::rendered(&repo_root).expect("canonical plan generator");
        assert_eq!(
            names_rendered, NAMES,
            "canonical_subr_names.tsv is stale; run `cargo xtask canonical-subr-plan`"
        );
        assert_eq!(
            plan_rendered, PLAN,
            "canonical_subr_step_plan.tsv is stale; run `cargo xtask canonical-subr-plan`"
        );

        let names = parse_names(NAMES);
        let steps = parse_plan(PLAN);
        assert!(names.len() > 1_000, "canonical plan lost most of its names");

        // Pin the platform registrar separately from eval-owned w32notify.
        // Selecting its name family also catches an incorrect cfg or layer.
        let windows: Vec<_> = names
            .iter()
            .filter(|row| row.name.starts_with("w32-"))
            .map(|row| {
                (
                    row.name.as_str(),
                    row.min,
                    row.max,
                    row.layer.as_str(),
                    row.cfg.as_str(),
                )
            })
            .collect();
        assert_eq!(
            windows,
            [
                ("w32-short-file-name", 1, Some(1), "system", "windows"),
                ("w32-long-file-name", 1, Some(1), "system", "windows"),
                ("w32-get-valid-codepages", 0, Some(0), "system", "windows"),
                ("w32-get-console-codepage", 0, Some(0), "system", "windows"),
                ("w32-set-console-codepage", 1, Some(1), "system", "windows"),
                (
                    "w32-get-console-output-codepage",
                    0,
                    Some(0),
                    "system",
                    "windows"
                ),
                (
                    "w32-set-console-output-codepage",
                    1,
                    Some(1),
                    "system",
                    "windows"
                ),
                ("w32-get-codepage-charset", 1, Some(1), "system", "windows"),
                ("w32-shell-execute", 2, Some(4), "system", "windows"),
                (
                    "w32-use-virtual-terminal-p",
                    0,
                    Some(0),
                    "display",
                    "windows"
                ),
            ],
            "the canonical plan must retain the cfg(windows) registrar"
        );

        let mut seen = std::collections::BTreeSet::new();
        for row in &names {
            assert!(
                seen.insert(row.name.as_str()),
                "duplicate canonical name {:?}",
                row.name
            );
            assert!(
                !row.max.is_some_and(|max| max < row.min),
                "{}: max {:?} is below min {}",
                row.name,
                row.max,
                row.min
            );
            assert!(
                crate::host_cfg::HostCfgClass::from_label(&row.cfg).is_some(),
                "{}: unknown cfg label {:?}",
                row.name,
                row.cfg
            );
        }

        // Steps partition the names table in order, and each step's rows all
        // carry the step's layer.
        let mut next = 1usize;
        let mut ids = std::collections::BTreeSet::new();
        for step in &steps {
            assert!(
                ids.insert(step.id.as_str()),
                "duplicate step id {:?}",
                step.id
            );
            assert_eq!(
                step.first, next,
                "step {} is not contiguous with its predecessor",
                step.id
            );
            assert!(
                step.first + step.count <= names.len() + 1,
                "step {} runs past the names table",
                step.id
            );
            for row in &names[step.first - 1..step.first - 1 + step.count] {
                assert_eq!(
                    row.layer, step.layer,
                    "step {} covers a row from layer {:?}",
                    step.id, row.layer
                );
            }
            next += step.count;
        }
        assert_eq!(next, names.len() + 1, "plan does not cover every name row");

        // The eval-owned pieces occur once each, in production order; only
        // the event-properties step is empty, and it carries the marker.
        let eval_ids: Vec<&str> = steps
            .iter()
            .filter(|step| step.kind == "eval_call")
            .map(|step| step.id.as_str())
            .collect();
        let expected_eval_ids: Vec<&str> = super::CanonicalEvalStep::ALL
            .iter()
            .map(|step| step.id())
            .collect();
        assert_eq!(
            eval_ids, expected_eval_ids,
            "the plan's eval ids and the walker's exhaustive CanonicalEvalStep disagree"
        );
        for step in steps.iter().filter(|step| step.kind == "eval_call") {
            if super::CanonicalEvalStep::from_id(&step.id)
                == Some(super::CanonicalEvalStep::EventProperties)
            {
                assert_eq!(step.count, 0, "event-properties must register no subr");
                assert_eq!(step.marker, "init_event_symbol_properties");
            } else {
                assert!(step.count > 0, "empty eval step {}", step.id);
                assert_eq!(step.marker, "-", "unexpected marker on {}", step.id);
            }
        }

        // Display ids are descriptive and stable (the origin batch keys or
        // the run's first subr), never positional, so inserting an unrelated
        // plan row cannot renumber the display variants. The other segments
        // only carry non-eval, non-display layers.
        let mut display_runs = 0usize;
        for step in &steps {
            assert!(
                matches!(
                    step.kind.as_str(),
                    "eval_call" | "display_segment" | "upper_segment"
                ),
                "unknown step kind {:?}",
                step.kind
            );
            if step.kind == "display_segment" {
                display_runs += 1;
                assert!(
                    !step.id.is_empty()
                        && step
                            .id
                            .chars()
                            .all(|character| character.is_ascii_alphanumeric() || character == '_'),
                    "display id {:?} is not identifier-like",
                    step.id
                );
                assert!(
                    !step.id.as_bytes()[0].is_ascii_digit(),
                    "display id {:?} starts with a digit",
                    step.id
                );
                assert!(
                    !(step.id.starts_with("display.run")
                        && step.id["display.run".len()..]
                            .chars()
                            .all(|character| character.is_ascii_digit())),
                    "positional display-run id {:?}; derive a descriptive id",
                    step.id
                );
            } else if step.kind == "upper_segment" {
                assert_ne!(step.layer, "display");
                assert_ne!(step.layer, "eval");
            }
        }
        assert!(display_runs > 0, "no display segments in the plan");

        // The plan's upper subsequence is exactly the H3 snapshot's names;
        // the H3 test pins the snapshot to the compiled registration table.
        let mut plan_upper: Vec<&str> = names
            .iter()
            .filter(|row| row.layer != "eval")
            .map(|row| row.name.as_str())
            .collect();
        let mut snapshot: Vec<&str> = SNAPSHOT
            .lines()
            .skip(1)
            .map(|line| line.split('\t').next().expect("snapshot name"))
            .collect();
        plan_upper.sort_unstable();
        snapshot.sort_unstable();
        assert_eq!(
            plan_upper, snapshot,
            "the plan's upper names differ from the H3 snapshot"
        );
    }

    /// W-REG mechanical H3 gate (lead ruling): expanding the step plan in
    /// order must yield exactly the canonical name sequence. After a row move
    /// the plan's step kinds/ids/positions may be regenerated, but the
    /// expanded sequence may not change.
    #[test]
    fn the_expanded_plan_yields_the_names_sequence() {
        let names = parse_names(NAMES);
        let steps = parse_plan(PLAN);
        let mut expanded = Vec::new();
        for step in &steps {
            expanded.extend(
                names[step.first - 1..step.first - 1 + step.count]
                    .iter()
                    .map(|row| {
                        (
                            row.name.clone(),
                            row.min,
                            row.max,
                            row.layer.clone(),
                            row.cfg.clone(),
                        )
                    }),
            );
        }
        let expected: Vec<_> = names
            .iter()
            .map(|row| {
                (
                    row.name.clone(),
                    row.min,
                    row.max,
                    row.layer.clone(),
                    row.cfg.clone(),
                )
            })
            .collect();
        assert_eq!(
            expanded, expected,
            "expanding the canonical step plan does not reproduce the name sequence"
        );
    }

    /// W-REG mechanical H3 gate (peer criterion): the upper ledger is
    /// semantically identical to the canonical plan's non-eval rows: same
    /// name set, arity, layer and cfg. Ledger order may change with the
    /// direct/batch partition; the semantic mapping may not.
    #[test]
    fn the_upper_ledger_matches_the_canonical_names_set_and_fields() {
        let names = parse_names(NAMES);
        let mut ledger = std::collections::BTreeMap::new();
        for row in parse_names(SNAPSHOT) {
            assert!(
                ledger
                    .insert(row.name.clone(), (row.min, row.max, row.layer, row.cfg),)
                    .is_none(),
                "duplicate upper ledger name {:?}",
                row.name
            );
        }
        let mut canonical = 0usize;
        for row in &names {
            if row.layer == "eval" {
                continue;
            }
            canonical += 1;
            let Some((min, max, layer, cfg)) = ledger.get(&row.name) else {
                panic!(
                    "canonical upper name {:?} is missing from the H3 ledger",
                    row.name
                );
            };
            assert_eq!(
                (*min, *max, layer.as_str(), cfg.as_str()),
                (row.min, row.max, row.layer.as_str(), row.cfg.as_str()),
                "H3 ledger row for {:?} is not arity/layer/cfg identical to the plan",
                row.name
            );
        }
        assert_eq!(
            ledger.len(),
            canonical,
            "the H3 ledger has names the canonical plan does not carry"
        );
    }

    /// W-REG R0 loud-failure gate: the owner manifest must either resolve a
    /// registrar or fail with the module, owning crate, segment id and the
    /// parsed row counts of the known segments.
    #[test]
    fn the_owner_manifest_names_or_rejects_every_registrar() {
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert_eq!(
            generator::owner_manifest_probe_for_test(
                &repo_root,
                "crate::emacs_core::sqlite",
                None,
            )
            .expect("known sqlite registrar"),
            ("neovm-system", "sqlite")
        );

        let error = generator::owner_manifest_probe_for_test(
            &repo_root,
            "crate::emacs_core::sqlite",
            Some("NoSuchSegment"),
        )
        .expect_err("unknown segment must fail");
        for needle in [
            "NoSuchSegment",
            "crate::emacs_core::sqlite",
            "neovm-system",
            "rows)",
        ] {
            assert!(
                error.contains(needle),
                "segment diagnostic is missing {needle:?}: {error}"
            );
        }

        let error =
            generator::owner_manifest_probe_for_test(&repo_root, "no::such::registrar", None)
                .expect_err("unknown registrar must fail");
        assert!(
            error.contains("unknown batch registrar `no::such::registrar`"),
            "{error}"
        );
        assert!(error.contains("owner manifest"), "{error}");
    }
}

/// Eval-side T6 pin: a fresh unit-runtime context registers exactly the
/// canonical plan's host-active rows, in plan order, with the event marker
/// between the upper names and the public batch. This is the eval half of the
/// literal-equality gate; core's production trace and the display runtime are
/// the other halves.
/// Eval-side T6 pin: a fresh unit-runtime context registers exactly the
/// shared expectation builder's sequence (the plan's host-active rows plus the
/// event marker). This is the eval half of the literal-equality gate; core's
/// production trace and display's unit runtime are the other halves.
#[cfg(test)]
mod plan_walk_trace {
    use super::unit_runtime;
    use crate::emacs_core::eval::Context;
    use crate::emacs_core::subr::{
        reset_registered_subr_trace_for_test, take_registered_subr_trace_for_test,
    };

    #[test]
    fn the_unit_runtime_walks_the_canonical_plan_in_host_active_order() {
        reset_registered_subr_trace_for_test();
        let _context = Context::new(unit_runtime());
        let trace = take_registered_subr_trace_for_test();
        assert_eq!(
            trace,
            super::canonical_host_active_trace_for_test(),
            "the unit runtime's registration trace diverges from the canonical plan"
        );
    }
}

/// The event step must EXECUTE production initialization, not only witness
/// it. At the pre-r2 shape the walk recorded the marker without running
/// `init_event_symbol_properties`, so these properties stayed nil.
#[cfg(test)]
mod event_properties_regression {
    use crate::emacs_core::eval::Context;
    use neovm_value::value::Value;

    fn eval(context: &mut Context, form: &str) -> Value {
        context.eval_str(form).expect(form)
    }

    #[test]
    fn the_unit_runtime_initializes_event_symbol_properties() {
        let mut context = Context::new(crate::test_utils::unit_runtime());
        assert_eq!(
            eval(&mut context, "(get 'mouse-movement 'event-kind)"),
            Value::symbol("mouse-movement")
        );
        assert_eq!(
            eval(&mut context, "(get 'mouse-movement 'event-symbol-elements)"),
            Value::list(vec![Value::symbol("mouse-movement")])
        );
        assert_eq!(
            eval(&mut context, "(get 'return 'event-symbol-elements)"),
            Value::list(vec![Value::symbol("return")])
        );
    }
}
/// T7 construction census (LEAD 06:4xZ): a plain `Context::new` under the
/// eval unit runtime must reach only absent-by-construction UNLINKED slots.
/// A Refused hit is the PANIC path, which aborts construction and would make
/// every constructor-switched BASIC test unusable at P2; this test is the
/// executed fence for the census. The smoke forms are eval-layer paths only:
/// upper-layer subr stand-ins in `UPPER_SUBRS` panic by design and are out of
/// scope here.
#[cfg(test)]
mod unit_runtime_construction_census {
    use crate::emacs_core::eval::Context;

    type Hit = (
        super::unit_runtime::absent_layer_slots::AbsentLayerHit,
        &'static str,
    );

    fn refused_markers(hits: Vec<Hit>) -> Vec<&'static str> {
        hits.into_iter()
            .filter(|(kind, _)| {
                *kind == super::unit_runtime::absent_layer_slots::AbsentLayerHit::Refused
            })
            .map(|(_, marker)| marker)
            .collect()
    }

    #[test]
    fn unit_runtime_construction_reaches_only_unlinked_slots() {
        let hooks = super::unit_runtime();
        // Minting the hook proof is not construction; clear anything it
        // records so the census starts at Context::new.
        super::unit_runtime::absent_layer_slots::take_absent_layer_hits_for_test();
        let mut context = Context::new(hooks);
        let construction = refused_markers(
            super::unit_runtime::absent_layer_slots::take_absent_layer_hits_for_test(),
        );
        assert!(
            construction.is_empty(),
            "unit-runtime construction reached PANIC/Refused absent-layer slot(s): {construction:?}"
        );
        for form in [
            "(+ 1 2)",
            "(fboundp 'car)",
            "(symbol-name 'x)",
            "(let ((x 1)) x)",
            "(let ((f (lambda (x) (+ x 1)))) (funcall f 7))",
            "(if t 'yes 'no)",
        ] {
            let value = context.eval_str(form).expect(form);
            assert!(
                value.is_truthy(),
                "BASIC smoke form `{form}` returned false"
            );
        }
        let smoke = refused_markers(
            super::unit_runtime::absent_layer_slots::take_absent_layer_hits_for_test(),
        );
        assert!(
            smoke.is_empty(),
            "BASIC smoke paths reached PANIC/Refused absent-layer slot(s): {smoke:?}"
        );
    }

    /// Runtime paths, not construction: a collection reaches the
    /// current-buffer case-table sync, and ordinary printing reaches the
    /// terminal print-handle formatter. Both are honest absent-by-
    /// construction no-ops (`Ok(())`, `None`) and must record Unlinked,
    /// never Refused. Red before the T7 amendment: the collection panics
    /// with `ABSENT-LAYER core::case_tables.sync`, then printing panics
    /// with `ABSENT-LAYER display::terminal.print_handle`.
    #[test]
    fn unit_runtime_runtime_paths_reach_only_unlinked_slots() {
        let hooks = super::unit_runtime();
        super::unit_runtime::absent_layer_slots::take_absent_layer_hits_for_test();
        let mut context = Context::new(hooks);
        let _ = super::unit_runtime::absent_layer_slots::take_absent_layer_hits_for_test();
        context.gc_collect_exact();
        let gc = refused_markers(
            super::unit_runtime::absent_layer_slots::take_absent_layer_hits_for_test(),
        );
        assert!(
            gc.is_empty(),
            "gc_collect_exact reached PANIC/Refused absent-layer slot(s): {gc:?}"
        );
        let printed = crate::emacs_core::print::print_value(&neovm_value::value::Value::fixnum(1));
        assert_eq!(printed, "1");
        let print = refused_markers(
            super::unit_runtime::absent_layer_slots::take_absent_layer_hits_for_test(),
        );
        assert!(
            print.is_empty(),
            "print_value reached PANIC/Refused absent-layer slot(s): {print:?}"
        );
    }
}

/// Freshness guard for the H3 unit-runtime upper-subr source: the tracked
/// `upper_subrs.generated.rs` must be exactly what the generator renders from
/// the H3 ledger, and the ledger must still match the canonical plan.
#[cfg(test)]
mod upper_subrs_generated_drift {
    use crate::upper_subrs_generated_build_support as generator;

    #[test]
    fn the_upper_subrs_source_matches_the_ledger() {
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let rendered = generator::rendered(&repo_root).expect("upper-subrs generator");
        let tracked = include_str!("upper_subrs.generated.rs");
        assert_eq!(
            rendered, tracked,
            "upper_subrs.generated.rs is stale; run `cargo xtask upper-subrs`"
        );
    }
}

/// ASSERT-EMPTY contracts for upper-layer state the eval unit runtime cannot own.
#[cfg(test)]
mod absent_signal_and_fontset_state {
    use std::any::Any;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use crate::emacs_core::eval::Context;
    use crate::emacs_core::eval::data::fontset_state::{
        FontsetDataSnapshot, FontsetRegistrySnapshot,
    };
    use crate::emacs_core::eval::input_hooks::take_termination_signal;
    use crate::emacs_core::eval::lifecycle::{
        fontset_list_value, fontset_registry_snapshot, restore_fontset_registry,
    };
    use neovm_value::heap_types::LispString;

    fn empty_fontset() -> FontsetRegistrySnapshot {
        FontsetRegistrySnapshot {
            ordered_names: Vec::new(),
            alias_to_name: Vec::new(),
            fontsets: Vec::new(),
            generation: 0,
        }
    }

    fn panic_text(payload: Box<dyn Any + Send>) -> String {
        match payload.downcast::<String>() {
            Ok(text) => *text,
            Err(payload) => match payload.downcast::<&str>() {
                Ok(text) => (*text).to_owned(),
                Err(_) => "<non-string panic>".to_owned(),
            },
        }
    }

    #[test]
    fn an_unlinked_signal_handler_has_no_termination_signal() {
        let _context = Context::new(super::unit_runtime());
        assert_eq!(take_termination_signal(), None);
        assert_eq!(take_termination_signal(), None);
    }

    #[test]
    fn an_unlinked_fontset_round_trips_an_empty_snapshot() {
        let _context = Context::new(super::unit_runtime());
        assert_eq!(fontset_registry_snapshot(), empty_fontset());
        restore_fontset_registry(fontset_registry_snapshot());
        assert_eq!(fontset_registry_snapshot(), empty_fontset());
    }

    #[test]
    fn an_unlinked_fontset_rejects_every_nonempty_snapshot_field() {
        let _context = Context::new(super::unit_runtime());
        let name = LispString::from_utf8("fontset-nonempty");
        let mut snapshots = [
            empty_fontset(),
            empty_fontset(),
            empty_fontset(),
            empty_fontset(),
        ];
        snapshots[0].ordered_names.push(name.clone());
        snapshots[1]
            .alias_to_name
            .push((name.clone(), name.clone()));
        snapshots[2]
            .fontsets
            .push((name, FontsetDataSnapshot::default()));
        snapshots[3].generation = 1;
        for snapshot in snapshots {
            let err = catch_unwind(AssertUnwindSafe(|| restore_fontset_registry(snapshot)));
            let text = panic_text(err.expect_err("nonempty fontset must be refused"));
            assert!(
                text.contains("ABSENT-LAYER display::fontset.restore (non-empty registry)"),
                "fontset restore panic was {text}"
            );
        }
    }

    #[test]
    fn an_unlinked_fontset_behaviour_hook_still_panics_absent() {
        let _context = Context::new(super::unit_runtime());
        let err = catch_unwind(AssertUnwindSafe(fontset_list_value));
        let text = panic_text(err.expect_err("fontset list must still panic"));
        assert!(text.contains("ABSENT-LAYER display::fontset.list_value"));
    }
}

/// Module frames cannot exist without the unlinked system module loader.
#[cfg(test)]
mod absent_module_call_state {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use crate::emacs_core::eval::Context;
    use crate::emacs_core::eval::lifecycle::{
        dynamic_module_apply_module_function, dynamic_module_call_active, load_module,
    };
    use neovm_value::value::Value;

    #[test]
    fn an_unlinked_module_call_cannot_be_active() {
        let _context = Context::new(super::unit_runtime());
        assert!(!dynamic_module_call_active());
    }

    #[test]
    fn module_load_and_apply_still_panic_absent() {
        let mut context = Context::new(super::unit_runtime());
        let load = catch_unwind(AssertUnwindSafe(|| {
            load_module(&mut context, "unlinked-test-module.so".into())
        }));
        let apply = catch_unwind(AssertUnwindSafe(|| {
            dynamic_module_apply_module_function(&mut context, Value::NIL, Vec::new())
        }));
        for (result, marker) in [
            (load, "ABSENT-LAYER system::dynamic_module.load_module"),
            (
                apply,
                "ABSENT-LAYER system::dynamic_module.apply_module_function",
            ),
        ] {
            let payload = result.expect_err(marker);
            let text = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .expect("named ABSENT panic");
            assert!(text.contains(marker), "panic was {text}, wanted {marker}");
        }
    }
}

/// W-REG semantic baselines.
///
/// The effect inventory (`effect_inventory.inc`) is generated data whose dense
/// row indices are allowed to shift when a registration row moves into its
/// owning crate. What must NOT change is the semantic mapping from a subr name
/// to its kind, authority, E4 parallel class, variant and alias target. This
/// module pins that mapping through the runtime lookup
/// (`effect_catalog::inventory()`), never by dense index, against a checked-in
/// pre-move baseline.
#[cfg(test)]
mod wreg_effect_baseline {
    use crate::emacs_core::subr::effect_catalog;

    const BASELINE: &str =
        include_str!("emacs_core/lisp/native/subr/effect_inventory.semantic-baseline.tsv");

    fn runtime_rows() -> Vec<String> {
        let mut rows: Vec<String> = effect_catalog::inventory()
            .iter()
            .map(|entry| {
                format!(
                    "{:?}\t{}\t{:?}\t{:?}\t{:?}\t{:?}",
                    entry.kind,
                    entry.name,
                    entry.authority,
                    entry.class,
                    entry.variant,
                    entry.target,
                )
            })
            .collect();
        rows.sort();
        rows
    }

    fn baseline_rows() -> Vec<&'static str> {
        BASELINE
            .lines()
            .filter(|line| {
                !line.is_empty() && !line.starts_with('#') && !line.starts_with("kind\t")
            })
            .collect()
    }

    #[test]
    fn effect_inventory_semantic_mapping_matches_the_pre_move_baseline() {
        assert_eq!(
            runtime_rows(),
            baseline_rows(),
            "the effect inventory's name -> kind/authority/E4-class/variant/target \
             mapping changed; dense indices may shift, the semantic mapping may not"
        );
    }

    /// Fixture generator. Run with
    /// `cargo nextest run -p neovm-eval --lib -E 'test(print_effect_inventory_semantic_baseline)' --run-ignored ignored-only --no-capture`
    /// and replace the baseline file with the printed lines (header included).
    #[test]
    #[ignore = "fixture generator; prints the checked-in semantic baseline"]
    fn print_effect_inventory_semantic_baseline() {
        println!("kind\tname\tauthority\tclass\tvariant\ttarget");
        for row in runtime_rows() {
            println!("{row}");
        }
    }
}
