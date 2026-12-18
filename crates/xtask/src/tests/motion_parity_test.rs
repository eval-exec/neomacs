#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::support::*;
use crate::*;

// ---------------------------------------------------------------------------
// Ledger 210: the motion-parity harness must publish the frame it swept.
//
// `scripts/motion-parity-audit.el' asks 3312 questions about windows of a
// particular width, and the answers change with the terminal: the same tree
// answers COLD 130 / WARM 352 at 160 columns and COLD 160 / WARM 444 at 80.
// Ledger 205 published the first pair and ledger 209 the second, and the
// difference was read as a 30-cold / 92-warm motion regression that never
// existed.  The comparator used to SKIP the `CONFIG' lines, so neither its
// output nor its exit status could tell the two sweeps apart.
//
// The rule the fix installs is one sentence: a divergence count taken across
// two geometries is not a parity number, whatever made them differ.  So the two
// files must agree about the frame AND about every window they describe, or the
// comparison is refused -- with the disagreeing rows printed, so a real
// window-geometry divergence stays visible instead of being swallowed.
// ---------------------------------------------------------------------------

/// One `scripts/motion-parity-audit.el` output holding a single probe.
fn motion_parity_fixture(frame: (u32, u32), width: u32, height: u32, value: &str) -> String {
    format!(
        "GEOMETRY frame-width={} frame-height={} probes=1\n\
         CONFIG full-wrap width={width} height={height} tl=nil ww=nil tpww=50 vlm=nil\n\
         full-wrap|1|vm0|{value}\n",
        frame.0, frame.1
    )
}

fn run_motion_parity_compare(
    repo_root: &Path,
    gnu: &Path,
    neo: &Path,
    flags: &[&str],
) -> std::process::Output {
    let mut command = Command::new("python3");
    command
        .arg(repo_root.join("scripts/motion-parity-compare.py"))
        .arg(gnu)
        .arg(neo);
    for flag in flags {
        command.arg(flag);
    }
    command.output().expect("run motion-parity-compare.py")
}

fn motion_parity_repo_root() -> PathBuf {
    repository_root()
}

#[test]
#[cfg(unix)]
fn motion_parity_compare_refuses_two_sweeps_of_different_frames() {
    let fixture = test_temp_dir();
    let wide = fixture.join("gnu-160.txt");
    let narrow = fixture.join("neo-80.txt");
    fs::write(&wide, motion_parity_fixture((160, 49), 160, 47, "(0 1)")).unwrap();
    fs::write(&narrow, motion_parity_fixture((80, 23), 80, 21, "(0 1)")).unwrap();

    let output = run_motion_parity_compare(&motion_parity_repo_root(), &wide, &narrow, &[]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "a count taken across two frames is not a parity number, so the \
         comparator must refuse it:\n{combined}"
    );
    assert!(
        combined.contains("frame 160x49") && combined.contains("frame 80x23"),
        "the refusal must name both frames:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_compare_allows_a_geometry_mismatch_only_when_asked() {
    let fixture = test_temp_dir();
    let wide = fixture.join("gnu-160.txt");
    let narrow = fixture.join("neo-80.txt");
    fs::write(&wide, motion_parity_fixture((160, 49), 160, 47, "(0 1)")).unwrap();
    fs::write(&narrow, motion_parity_fixture((80, 23), 80, 21, "(0 1)")).unwrap();

    let output = run_motion_parity_compare(
        &motion_parity_repo_root(),
        &wide,
        &narrow,
        &["--allow-geometry-mismatch"],
    );
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "the override must let a deliberate geometry study proceed:\n{stdout}"
    );
    assert!(
        stdout.contains("GEOMETRY MISMATCH"),
        "and the headline must keep saying the count is suspect:\n{stdout}"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_compare_headline_carries_the_frame_it_measured() {
    let fixture = test_temp_dir();
    let gnu = fixture.join("gnu.txt");
    let neo = fixture.join("neo.txt");
    fs::write(&gnu, motion_parity_fixture((80, 23), 80, 21, "(0 1)")).unwrap();
    fs::write(&neo, motion_parity_fixture((80, 23), 80, 21, "(0 8)")).unwrap();

    let output = run_motion_parity_compare(&motion_parity_repo_root(), &gnu, &neo, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "one frame, one sweep, one comparison:\n{stdout}"
    );
    let headline = stdout.lines().next().unwrap_or_default();
    assert!(
        headline.contains("divergent=1"),
        "the probe still has to be counted:\n{stdout}"
    );
    assert!(
        headline.contains("frame 80x23"),
        "a pasted count must carry the frame it was measured in:\n{stdout}"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_compare_refuses_when_the_two_editors_describe_different_windows() {
    let fixture = test_temp_dir();
    let gnu = fixture.join("gnu.txt");
    let neo = fixture.join("neo.txt");
    // Same frame -- the same question -- but the two editors answer it with
    // different window heights.  A count over windows of different heights is
    // still not a parity number, so it is refused; the row is printed so a real
    // window-geometry divergence stays visible instead of being swallowed.
    fs::write(&gnu, motion_parity_fixture((80, 23), 80, 20, "(0 1)")).unwrap();
    fs::write(&neo, motion_parity_fixture((80, 23), 80, 21, "(0 1)")).unwrap();

    let output = run_motion_parity_compare(&motion_parity_repo_root(), &gnu, &neo, &[]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "windows of different heights are different questions:\n{combined}"
    );
    assert!(
        combined.contains("!! full-wrap"),
        "and the disagreeing row must be shown, marked the way ledger 201's \
         comparator marks its own:\n{combined}"
    );
    assert!(
        combined.contains("height=20") && combined.contains("height=21"),
        "with both answers named:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_pty_driver_reports_the_editor_exit_status() {
    // Ledger 210: this driver used to end in an unconditional `sys.exit(0)',
    // so an editor that crashed, was missing, or died on a signal was reported
    // as a successful sweep.  A driver that cannot fail is a false-green
    // generator, and the sweep runner's failure detection sits on top of it.
    let driver = motion_parity_repo_root().join("scripts/motion-parity-pty.py");
    let cases: [(&[&str], i32); 4] = [
        (&["/bin/sh", "-c", "exit 0"], 0),
        (&["/bin/sh", "-c", "exit 3"], 3),
        (&["/bin/sh", "-c", "kill -TERM $$"], 143),
        (&["/bin/no-such-editor"], 127),
    ];
    for (argv, expected) in cases {
        let output = Command::new("python3")
            .arg(&driver)
            .args(argv)
            .output()
            .expect("run motion-parity-pty.py");
        assert_eq!(
            output.status.code(),
            Some(expected),
            "the driver must report {argv:?}'s own status, not its own optimism"
        );
    }
}

#[test]
#[cfg(unix)]
fn motion_parity_audit_run_fails_when_the_sweep_wrote_no_probes() {
    // A sweep that wrote nothing is a failed sweep, even when the editor exits
    // 0 -- the question a check must answer is what it reports when the
    // artifact is EMPTY, not only when it is absent.
    let repo_root = motion_parity_repo_root();
    let fixture = test_temp_dir();
    let out = fixture.join("no-probes.txt");
    let output = Command::new("bash")
        .arg(repo_root.join("scripts/l205-audit-run.sh"))
        .args(["/bin/sh", "scripts/motion-parity-audit.el", "L195_OUT"])
        .arg(&out)
        .args(["L195_REDISPLAY", "0", "80", "24"])
        .current_dir(&repo_root)
        .output()
        .expect("run l205-audit-run.sh");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "an empty sweep must not be reported as a good one:\n{combined}"
    );
    assert!(
        combined.contains("produced no probes"),
        "and it must say which editor produced nothing:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_audit_run_says_when_the_editor_itself_could_not_be_run() {
    // Ledger 211, from a real incident.  A rebuild in the SHARED GNU mirror
    // deleted `src/emacs' mid-session, so the shared user-level `emacs' symlink became
    // a broken symlink and the sweep's GNU side exited 127 with an EMPTY pty
    // log.
    //
    // Ledger 210's guards did their job and this test is not about them: the
    // driver reported 127 instead of 0, the runner failed instead of
    // publishing, and the sweep printed `SWEEP FAILED (gnu)' -- naming the
    // SIDE -- and `SWEEP INCOMPLETE'.  Nothing was published.  What the runner
    // did NOT do was say WHY: it knows the editor's exit status and does not
    // interpret it, so a missing editor reads as the same generic "produced no
    // probes" as an editor that ran and wrote nothing.  Those are different
    // failures and only one of them is about the sweep.
    //
    // 127 is the shell's own answer for "not found or not executable", and it
    // is what scripts/motion-parity-pty.py deliberately exits with.
    let repo_root = motion_parity_repo_root();
    let fixture = test_temp_dir();
    let out = fixture.join("missing-editor.txt");
    let missing = fixture.join("no-such-editor");
    let output = Command::new("bash")
        .arg(repo_root.join("scripts/l205-audit-run.sh"))
        .arg(&missing)
        .args(["scripts/motion-parity-audit.el", "L195_OUT"])
        .arg(&out)
        .args(["L195_REDISPLAY", "0", "80", "24"])
        .current_dir(&repo_root)
        .output()
        .expect("run l205-audit-run.sh");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(127),
        "a missing editor must keep the shell's own status:\n{combined}"
    );
    assert!(
        combined.contains("could not be RUN"),
        "and the runner must say the EDITOR could not be run, not merely that \
         the sweep is empty -- those are different failures:\n{combined}"
    );
    assert!(
        combined.contains(&missing.display().to_string()),
        "naming the editor it could not run:\n{combined}"
    );
}

#[test]
fn motion_parity_sweep_publishes_every_documented_geometry() {
    // Ledger 210: one width cannot be the whole answer -- at 160 columns the
    // divergent set is a strict subset of the 80-column one -- so the sweep
    // that produces publishable numbers runs a documented SET.
    let sweep = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/scripts/motion-parity-sweep.sh"
    ));
    assert!(
        sweep.contains("WIDTH_SET=\"80x24 160x50\""),
        "80 for coverage, 160 for continuity with every number already published"
    );
    assert!(
        sweep.contains("for prot in cold warm"),
        "both protocols, because a defect in the scanner is invisible under WARM"
    );
    assert!(
        !sweep.contains("--allow-geometry-mismatch"),
        "the sweep that produces published numbers must never override the guard"
    );
    assert!(
        sweep.contains("SWEEP INCOMPLETE -- do not publish a partial set"),
        "a refused or failed cell has to stop the sweep being quoted"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_compare_refuses_a_sweep_that_did_not_write_its_probes() {
    // The most dangerous answer a comparator can give is a perfect one taken
    // from nothing.  Two empty files used to score `divergent=0' with exit 0,
    // and a header-only file -- geometry stamped, no probes -- did the same
    // while looking legitimate.  Ledger 210.
    let repo_root = motion_parity_repo_root();
    let fixture = test_temp_dir();

    let empty_a = fixture.join("empty-a.txt");
    let empty_b = fixture.join("empty-b.txt");
    fs::write(&empty_a, "").unwrap();
    fs::write(&empty_b, "").unwrap();
    let output = run_motion_parity_compare(&repo_root, &empty_a, &empty_b, &[]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(3),
        "an empty sweep must not score at all:\n{combined}"
    );
    assert!(
        combined.contains("0 probes"),
        "and it must say the sweep wrote nothing:\n{combined}"
    );

    // A sweep that wrote SOME of its probes is just as failed, and the file
    // says so itself: `probes=' is what the sweep declares it wrote.
    let full = fixture.join("full.txt");
    let short = fixture.join("short.txt");
    fs::write(&full, motion_parity_fixture((80, 23), 80, 21, "(0 1)")).unwrap();
    fs::write(
        &short,
        "GEOMETRY frame-width=80 frame-height=23 probes=2\n\
         CONFIG full-wrap width=80 height=21 tl=nil ww=nil tpww=50 vlm=nil\n\
         full-wrap|1|vm0|(0 1)\n",
    )
    .unwrap();
    let output = run_motion_parity_compare(&repo_root, &full, &short, &[]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(3),
        "a truncated sweep must not score either:\n{combined}"
    );
    assert!(
        combined.contains("1 probes, but the sweep says it wrote 2"),
        "and the file's own declaration is what catches it:\n{combined}"
    );
}

#[test]
fn motion_parity_audit_stamps_the_frame_and_the_window_height() {
    let audit = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/scripts/motion-parity-audit.el"
    ));
    assert!(
        audit.contains("\"GEOMETRY frame-width=%s frame-height=%s probes=%s\""),
        "the sweep must record the frame it ran in, because the answers depend on it"
    );
    assert!(
        audit.contains("CONFIG %s width=%s height=%s"),
        "and the window height too: `move-to-window-line' with nil asks for the \
         MIDDLE row, so a taller window is a different question"
    );
}

// ---------------------------------------------------------------------------
// Ledger 211: a parity count going DOWN is not evidence that a change helped.
//
// A behaviour change in the motion engines can fix twelve probes and break
// three, and the comparator's headline `divergent=' will still fall.  The
// number such a change owes its reader is NEWLY DIVERGENT -- probes the two
// editors agreed on before and disagree on after -- and it must be zero.
// `scripts/motion-parity-delta.py' computes it, and it inherits every refusal
// ledger 210 built into the comparator, because it asks a strictly harder
// question: two EMPTY files must not score `newly divergent 0', and a BEFORE
// taken at 160 columns against an AFTER taken at 80 is a geometry difference
// wearing a regression's clothes.
// ---------------------------------------------------------------------------

/// One `scripts/motion-parity-audit.el` output holding several probes.
fn motion_parity_fixture_probes(
    frame: (u32, u32),
    width: u32,
    height: u32,
    probes: &[(&str, &str)],
) -> String {
    let mut out = format!(
        "GEOMETRY frame-width={} frame-height={} probes={}\n\
         CONFIG full-wrap width={width} height={height} tl=nil ww=nil tpww=50 vlm=nil\n",
        frame.0,
        frame.1,
        probes.len()
    );
    for (motion, value) in probes {
        out.push_str(&format!("full-wrap|1|{motion}|{value}\n"));
    }
    out
}

fn run_motion_parity_delta(
    repo_root: &Path,
    before_gnu: &Path,
    before_neo: &Path,
    after_gnu: &Path,
    after_neo: &Path,
) -> std::process::Output {
    Command::new("python3")
        .arg(repo_root.join("scripts/motion-parity-delta.py"))
        .arg(before_gnu)
        .arg(before_neo)
        .arg(after_gnu)
        .arg(after_neo)
        .output()
        .expect("run motion-parity-delta.py")
}

fn motion_parity_delta_output(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
#[cfg(unix)]
fn motion_parity_delta_refuses_a_sweep_that_wrote_nothing() {
    let fixture = test_temp_dir();
    let before_gnu = fixture.join("before-gnu.txt");
    let before_neo = fixture.join("before-neo.txt");
    let after_gnu = fixture.join("after-gnu.txt");
    let after_neo = fixture.join("after-neo.txt");
    let probes = motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 1)")]);
    fs::write(&before_gnu, &probes).unwrap();
    fs::write(&before_neo, &probes).unwrap();
    // The dangerous answer is available here: two EMPTY files hold no
    // disagreements, so a naive delta would report `newly divergent 0' -- a
    // perfect result taken from nothing.
    fs::write(&after_gnu, "").unwrap();
    fs::write(&after_neo, "").unwrap();

    let output = run_motion_parity_delta(
        &motion_parity_repo_root(),
        &before_gnu,
        &before_neo,
        &after_gnu,
        &after_neo,
    );
    let combined = motion_parity_delta_output(&output);
    assert_eq!(
        output.status.code(),
        Some(3),
        "an empty AFTER sweep must be refused, not scored as a clean delta:\n{combined}"
    );
    assert!(
        combined.contains("the sweep wrote nothing"),
        "the refusal must say the sweep wrote nothing:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_delta_refuses_a_before_and_after_taken_in_different_frames() {
    let fixture = test_temp_dir();
    let before_gnu = fixture.join("before-gnu.txt");
    let before_neo = fixture.join("before-neo.txt");
    let after_gnu = fixture.join("after-gnu.txt");
    let after_neo = fixture.join("after-neo.txt");
    let wide = motion_parity_fixture_probes((160, 49), 160, 47, &[("vm0", "(0 1)")]);
    let narrow = motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 1)")]);
    fs::write(&before_gnu, &wide).unwrap();
    fs::write(&before_neo, &wide).unwrap();
    fs::write(&after_gnu, &narrow).unwrap();
    fs::write(&after_neo, &narrow).unwrap();

    let output = run_motion_parity_delta(
        &motion_parity_repo_root(),
        &before_gnu,
        &before_neo,
        &after_gnu,
        &after_neo,
    );
    let combined = motion_parity_delta_output(&output);
    assert_eq!(
        output.status.code(),
        Some(2),
        "a delta taken across two frames is a geometry difference, not a \
         regression, and must be refused:\n{combined}"
    );
    assert!(
        combined.contains("frame 160x49") && combined.contains("frame 80x23"),
        "the refusal must name both frames:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_delta_fails_when_a_probe_that_agreed_becomes_divergent() {
    let fixture = test_temp_dir();
    let before_gnu = fixture.join("before-gnu.txt");
    let before_neo = fixture.join("before-neo.txt");
    let after_gnu = fixture.join("after-gnu.txt");
    let after_neo = fixture.join("after-neo.txt");
    let gnu =
        motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 1)"), ("eovl", "(0 80)")]);
    fs::write(&before_gnu, &gnu).unwrap();
    fs::write(&after_gnu, &gnu).unwrap();
    // Before: `vm0' diverges and `eovl' agrees.  After: `vm0' is fixed and
    // `eovl' is broken.  The headline count is 1 in both, which is exactly the
    // case a headline cannot report.
    fs::write(
        &before_neo,
        motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 8)"), ("eovl", "(0 80)")]),
    )
    .unwrap();
    fs::write(
        &after_neo,
        motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 1)"), ("eovl", "(0 79)")]),
    )
    .unwrap();

    let output = run_motion_parity_delta(
        &motion_parity_repo_root(),
        &before_gnu,
        &before_neo,
        &after_gnu,
        &after_neo,
    );
    let combined = motion_parity_delta_output(&output);
    assert_eq!(
        output.status.code(),
        Some(4),
        "a probe that became divergent must fail the delta even though the \
         headline count did not move:\n{combined}"
    );
    assert!(
        combined.contains("NEWLY DIVERGENT  = 1") && combined.contains("full-wrap|1|eovl"),
        "the failure must count and NAME the newly divergent probe:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_delta_scores_a_fixed_probe_as_fixed() {
    let fixture = test_temp_dir();
    let before_gnu = fixture.join("before-gnu.txt");
    let before_neo = fixture.join("before-neo.txt");
    let after_gnu = fixture.join("after-gnu.txt");
    let after_neo = fixture.join("after-neo.txt");
    let gnu = motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 1)")]);
    fs::write(&before_gnu, &gnu).unwrap();
    fs::write(&after_gnu, &gnu).unwrap();
    fs::write(
        &before_neo,
        motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 8)")]),
    )
    .unwrap();
    fs::write(&after_neo, &gnu).unwrap();

    let output = run_motion_parity_delta(
        &motion_parity_repo_root(),
        &before_gnu,
        &before_neo,
        &after_gnu,
        &after_neo,
    );
    let combined = motion_parity_delta_output(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "a delta that fixes a probe and breaks none must pass:\n{combined}"
    );
    assert!(
        combined.contains("fixed            = 1")
            && combined.contains("NEWLY DIVERGENT  = 0")
            && combined.contains("[frame 80x23]"),
        "the delta must report the fix, the zero, and the frame:\n{combined}"
    );
}
