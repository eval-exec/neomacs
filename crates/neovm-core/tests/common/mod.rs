use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use neomacs_test_env::{
    CanonicalEnvironment, CanonicalProfile, PinnedCommand, TestScratchDir, bounded_temp_dir,
};

use neovm_core::emacs_core::format_eval_result_with_eval;
use neovm_core::emacs_core::load::apply_runtime_startup_state;
use neovm_core::emacs_core::load_boot::create_bootstrap_evaluator_cached;
use neovm_core::emacs_core::pdump;

thread_local! {
    static RUNTIME_TEMPLATE: RefCell<Option<neovm_core::emacs_core::pdump::types::DumpContextState>> =
        const { RefCell::new(None) };
}

/// The canonical environment shared by every comparison in this test process.
///
/// The two `TempDir`s are kept alive for the whole process so the paths the
/// spawned GNU and the in-process Neomacs both see remain valid (and equal).
/// `bounded_temp_dir` keeps them short enough for any unix socket a form binds.
struct LegacyCanonicalHarness {
    _home: tempfile::TempDir,
    _tmp: tempfile::TempDir,
    environment: CanonicalEnvironment,
}

fn canonical_harness() -> &'static LegacyCanonicalHarness {
    static HARNESS: OnceLock<LegacyCanonicalHarness> = OnceLock::new();
    HARNESS.get_or_init(|| {
        let home = bounded_temp_dir("nv-compat-home-").expect("create canonical compat HOME");
        let tmp = bounded_temp_dir("nv-compat-tmp-").expect("create canonical compat TMPDIR");
        let environment = CanonicalEnvironment::new(
            CanonicalProfile::Oracle,
            home.path(),
            tmp.path(),
            workspace_root(),
        )
        .expect("canonical compat environment");
        LegacyCanonicalHarness {
            _home: home,
            _tmp: tmp,
            environment,
        }
    })
}

/// One test's shared canonical HOME/TMPDIR and environment pins.
/// Keep this owner alive through both engines, wrappers and final assertions.
pub struct CanonicalHarness {
    _home: TestScratchDir,
    _tmp: TestScratchDir,
    environment: CanonicalEnvironment,
}

impl CanonicalHarness {
    /// Borrow this test's temporary tree through all engine calls and assertions.
    pub fn tmpdir(&self) -> &Path {
        self.environment.tmpdir()
    }

    pub fn new(label: &str) -> Self {
        let home = TestScratchDir::bounded(&format!("nv-home-{label}"))
            .expect("create canonical compat HOME");
        let tmp = TestScratchDir::bounded(&format!("nv-tmp-{label}"))
            .expect("create canonical compat TMPDIR");
        let environment = CanonicalEnvironment::new(
            CanonicalProfile::Oracle,
            home.path(),
            tmp.path(),
            workspace_root(),
        )
        .expect("canonical compat environment");
        Self {
            _home: home,
            _tmp: tmp,
            environment,
        }
    }
}

/// The attested GNU oracle every comparison in this test crate runs against.
///
/// Resolution and identity attestation are centralized in
/// `neomacs_test_oracle::gnu`: `NEOVM_FORCE_ORACLE_PATH` when set, otherwise
/// the pinned reference check on the `emacs` found on `PATH`.  A missing or
/// mismatched oracle PANICS here; a parity test must never skip or compare
/// against an unpinned editor.
pub fn oracle_emacs_path() -> PathBuf {
    neomacs_test_oracle::gnu::gnu_oracle().executable_path()
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub fn repo_root() -> PathBuf {
    workspace_root()
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub fn gnu_window_c_path() -> Option<PathBuf> {
    let mut dir = repo_root();
    for _ in 0..5 {
        let candidate = dir.join("emacs-mirror/emacs/src/window.c");
        if candidate.exists() {
            return Some(candidate);
        }
        if !dir.pop() {
            break;
        }
    }
    None
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub fn elisp_string(path: &Path) -> String {
    format!(
        "\"{}\"",
        path.to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    )
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn write_temp_elisp_file(
    prefix: &str,
    suffix: &str,
    content: &str,
) -> Result<tempfile::TempPath, String> {
    let mut file = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(suffix)
        .tempfile()
        .map_err(|e| format!("failed to create temp Elisp file: {e}"))?;
    file.write_all(content.as_bytes())
        .map_err(|e| format!("failed to write temp Elisp file: {e}"))?;
    file.flush()
        .map_err(|e| format!("failed to flush temp Elisp file: {e}"))?;
    Ok(file.into_temp_path())
}

/// Cap the oracle process's address space so a runaway evaluation dies
/// at the rlimit instead of in the system OOM killer. Mirrors
/// crates/neovm-oracle-tests/src/common.rs apply_virtual_memory_limit.
#[cfg(unix)]
fn apply_memory_limit(cmd: &mut PinnedCommand, mem_limit_bytes: u64) {
    if !neomacs_infra::ADDRESS_SPACE_LIMIT_SUPPORTED {
        return;
    }
    cmd.limit_address_space(mem_limit_bytes);
}

/// RLIMIT_AS is Unix-only; non-Unix hosts run the oracle unlimited.
#[cfg(not(unix))]
fn apply_memory_limit(_cmd: &mut PinnedCommand, _mem_limit_bytes: u64) {}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub fn run_oracle_eval(form: &str) -> Result<String, String> {
    let oracle_bin = oracle_emacs_path();

    let form_path = write_temp_elisp_file("neovm-oracle-form-", ".el", form)?;
    let program = r#"(condition-case err
    (let ((source-buf (generate-new-buffer " *neovm-oracle-form*"))
          (last nil))
      (unwind-protect
          (progn
            (with-current-buffer source-buf
              (insert-file-contents (getenv "NEOVM_ORACLE_FORM_FILE"))
              (goto-char (point-min)))
            (condition-case nil
                (while t
                  (setq last (eval (read source-buf) t)))
              (end-of-file last))
            (princ (concat "OK " (prin1-to-string last))))
        (when (buffer-live-p source-buf)
          (kill-buffer source-buf)))))
  (error
   (princ (concat "ERR " (prin1-to-string err)))))"#;

    let mem_limit_mb = std::env::var("NEOVM_ORACLE_MEM_LIMIT_MB")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(500);
    let mem_limit_bytes = mem_limit_mb * 1024 * 1024;

    // The canonical environment (`CanonicalProfile::Oracle`) pins the locale,
    // TZ, login/full name, HOME, TMPDIR and umask the expectations were
    // recorded under; the in-process Neomacs side receives the same answers
    // through `lisp_environment_form` below.
    let mut cmd = canonical_harness().environment.command(oracle_bin);
    cmd.env("NEOVM_ORACLE_FORM_FILE", form_path.as_os_str())
        .env("EMACSNATIVELOADPATH", "/dev/null")
        .args([
            "--batch",
            "-Q",
            "--eval",
            "(setq native-comp-jit-compilation nil inhibit-automatic-native-compilation t native-comp-enable-subr-trampolines nil)",
            "--eval",
            program,
        ]);

    apply_memory_limit(&mut cmd, mem_limit_bytes);

    let output = cmd
        .output()
        .map_err(|e| format!("failed to run GNU Emacs oracle: {e}"))?;

    if !output.status.success() {
        return Err(format!(
            "GNU Emacs oracle failed: status={}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
impl CanonicalHarness {
    pub fn run_oracle_eval(&self, form: &str) -> Result<String, String> {
        let oracle_bin = oracle_emacs_path();

        let form_path = write_temp_elisp_file("neovm-oracle-form-", ".el", form)?;
        let program = r#"(condition-case err
    (let ((source-buf (generate-new-buffer " *neovm-oracle-form*"))
          (last nil))
      (unwind-protect
          (progn
            (with-current-buffer source-buf
              (insert-file-contents (getenv "NEOVM_ORACLE_FORM_FILE"))
              (goto-char (point-min)))
            (condition-case nil
                (while t
                  (setq last (eval (read source-buf) t)))
              (end-of-file last))
            (princ (concat "OK " (prin1-to-string last))))
        (when (buffer-live-p source-buf)
          (kill-buffer source-buf)))))
  (error
   (princ (concat "ERR " (prin1-to-string err)))))"#;

        let mem_limit_mb = std::env::var("NEOVM_ORACLE_MEM_LIMIT_MB")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(500);
        let mem_limit_bytes = mem_limit_mb * 1024 * 1024;

        // The canonical environment (`CanonicalProfile::Oracle`) pins the locale,
        // TZ, login/full name, HOME, TMPDIR and umask the expectations were
        // recorded under; the in-process Neomacs side receives the same answers
        // through `lisp_environment_form` below.
        let mut cmd = self.environment.command(oracle_bin);
        cmd.env("NEOVM_ORACLE_FORM_FILE", form_path.as_os_str())
        .env("EMACSNATIVELOADPATH", "/dev/null")
        .args([
            "--batch",
            "-Q",
            "--eval",
            "(setq native-comp-jit-compilation nil inhibit-automatic-native-compilation t native-comp-enable-subr-trampolines nil)",
            "--eval",
            program,
        ]);

        apply_memory_limit(&mut cmd, mem_limit_bytes);

        let output = cmd
            .output()
            .map_err(|e| format!("failed to run GNU Emacs oracle: {e}"))?;

        if !output.status.success() {
            return Err(format!(
                "GNU Emacs oracle failed: status={}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            ));
        }

        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up

/// Runtime workspace root: nextest's NEXTEST_WORKSPACE_ROOT when present,
/// the compile-time constant otherwise (see neovm-core test_utils).
pub fn workspace_root() -> std::path::PathBuf {
    std::env::var_os("NEXTEST_WORKSPACE_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_WORKSPACE_DIR")))
}

pub fn run_neovm_eval(form: &str) -> Result<String, String> {
    let mut eval = RUNTIME_TEMPLATE.with(|slot| {
        if slot.borrow().is_none() {
            let mut template = create_bootstrap_evaluator_cached()
                .map_err(|_| "NeoVM bootstrap failed".to_string())?;
            apply_runtime_startup_state(&mut template)
                .map_err(|_| "NeoVM runtime startup failed".to_string())?;
            // Cache startup state without any test owner's canonical paths.
            *slot.borrow_mut() = Some(pdump::snapshot_evaluator(&template));
        }

        let template = slot.borrow();
        let snapshot = template
            .as_ref()
            .ok_or_else(|| "NeoVM runtime template unavailable".to_string())?;
        pdump::restore_snapshot(
            snapshot,
            neovm_core::emacs_core::eval_hook_installers::install_eval_hooks(),
        )
        .map_err(|e| format!("NeoVM runtime clone failed: {e}"))
    })?;
    // Every restore must receive THIS owner's paths, even when another scope
    // initialized the runtime template on the same thread.
    let canonical = canonical_harness().environment.lisp_environment_form();
    eval.eval_str(&canonical)
        .map_err(|_| "NeoVM canonical environment failed".to_string())?;
    eval.set_lexical_binding(true);
    let result = eval.eval_str(form);
    Ok(format_eval_result_with_eval(&eval, &result))
}

impl CanonicalHarness {
    pub fn run_neovm_eval(&self, form: &str) -> Result<String, String> {
        let mut eval = RUNTIME_TEMPLATE.with(|slot| {
            if slot.borrow().is_none() {
                let mut template = create_bootstrap_evaluator_cached()
                    .map_err(|_| "NeoVM bootstrap failed".to_string())?;
                apply_runtime_startup_state(&mut template)
                    .map_err(|_| "NeoVM runtime startup failed".to_string())?;
                // Cache startup state without any test owner's canonical paths.
                *slot.borrow_mut() = Some(pdump::snapshot_evaluator(&template));
            }

            let template = slot.borrow();
            let snapshot = template
                .as_ref()
                .ok_or_else(|| "NeoVM runtime template unavailable".to_string())?;
            pdump::restore_snapshot(
                snapshot,
                neovm_core::emacs_core::eval_hook_installers::install_eval_hooks(),
            )
            .map_err(|e| format!("NeoVM runtime clone failed: {e}"))
        })?;
        // Every restore must receive THIS owner's paths, even when another scope
        // initialized the runtime template on the same thread.
        let canonical = self.environment.lisp_environment_form();
        eval.eval_str(&canonical)
            .map_err(|_| "NeoVM canonical environment failed".to_string())?;
        eval.set_lexical_binding(true);
        let result = eval.eval_str(form);
        Ok(format_eval_result_with_eval(&eval, &result))
    }
}

#[cfg(test)]
mod canonical_scope_tests {
    use super::*;

    #[test]
    fn canonical_scope_removes_home_and_tmp_after_its_owner_drops() {
        let (home, tmp) = {
            let harness = CanonicalHarness::new("core-scope-cleanup");
            let home = harness.environment.home().to_path_buf();
            let tmp = harness.environment.tmpdir().to_path_buf();
            assert!(home.is_dir() && tmp.is_dir());
            assert_ne!(home, tmp);
            (home, tmp)
        };
        assert!(!home.exists());
        assert!(!tmp.exists());
    }

    #[test]
    fn canonical_scope_reapplies_current_paths_after_every_runtime_restore() {
        let form = "(list (getenv \"HOME\") (getenv \"TMPDIR\"))";
        let expected = |harness: &CanonicalHarness| {
            format!(
                "OK ({} {})",
                elisp_string(harness.environment.home()),
                elisp_string(harness.environment.tmpdir()),
            )
        };
        let (first_home, first_tmp) = {
            let first = CanonicalHarness::new("core-scope-template-first");
            assert_eq!(first.run_neovm_eval(form).unwrap(), expected(&first));
            (
                first.environment.home().to_path_buf(),
                first.environment.tmpdir().to_path_buf(),
            )
        };
        assert!(!first_home.exists() && !first_tmp.exists());
        assert!(RUNTIME_TEMPLATE.with(|slot| slot.borrow().is_some()));
        let second = CanonicalHarness::new("core-scope-template-second");
        assert_ne!(second.environment.home(), first_home.as_path());
        assert_ne!(second.environment.tmpdir(), first_tmp.as_path());
        assert_eq!(second.run_neovm_eval(form).unwrap(), expected(&second));
        // A form may change its evaluator's environment. The next restore must
        // receive the owner's pins again, without modifying the shared template.
        assert_eq!(
            second
                .run_neovm_eval("(progn (setenv \"HOME\" \"scope-mutation\") (getenv \"HOME\"))")
                .unwrap(),
            "OK \"scope-mutation\"",
        );
        assert_eq!(second.run_neovm_eval(form).unwrap(), expected(&second));
    }
}
