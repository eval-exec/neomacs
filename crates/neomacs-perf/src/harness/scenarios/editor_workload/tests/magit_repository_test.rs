use super::*;

fn git_stdout(repository: &Path, arguments: &[&str]) -> String {
    let output = magit_fixture_git_command(repository)
        .args(arguments)
        .output()
        .expect("launch git");
    assert!(output.status.success(), "git {arguments:?} failed");
    String::from_utf8(output.stdout).expect("utf-8 git output")
}

#[test]
fn log_history_has_the_requested_commits_and_is_deterministic() {
    let first = tempfile::tempdir().expect("first run directory");
    let second = tempfile::tempdir().expect("second run directory");
    for directory in [first.path(), second.path()] {
        run_git(directory, &["init", "--quiet", "--initial-branch=main"])
            .expect("init log repository");
        prepare_log_history(directory, 64).expect("prepare log history");
    }
    assert_eq!(
        git_stdout(first.path(), &["rev-list", "--count", "main"]).trim(),
        "64"
    );
    assert_eq!(
        git_stdout(first.path(), &["rev-parse", "HEAD"]),
        git_stdout(second.path(), &["rev-parse", "HEAD"])
    );
}

#[test]
fn magit_log_commit_count_matches_the_five_doublings() {
    assert_eq!(MAGIT_LOG_INITIAL_LIMIT, 1024);
    assert_eq!(MAGIT_LOG_DOUBLINGS, 5);
    assert_eq!(MAGIT_LOG_COMMITS, 32_768);
    assert_eq!(
        MAGIT_LOG_INITIAL_LIMIT << MAGIT_LOG_DOUBLINGS,
        MAGIT_LOG_COMMITS
    );
}

#[test]
fn prepare_magit_log_doubling_repository_produces_full_history_and_disables_gc() {
    let run_dir = tempfile::tempdir().expect("run directory");
    let repo = prepare_magit_repository(run_dir.path(), ScenarioId::MagitLogDoubling)
        .expect("prepare magit-log-doubling fixture");
    assert_eq!(
        git_stdout(&repo, &["rev-list", "--count", "main"]).trim(),
        MAGIT_LOG_COMMITS.to_string()
    );
    assert_eq!(
        git_stdout(&repo, &["config", "--local", "--get", "maintenance.auto"]).trim(),
        "false"
    );
    assert_eq!(
        git_stdout(&repo, &["config", "--local", "--get", "gc.auto"]).trim(),
        "0"
    );
}
