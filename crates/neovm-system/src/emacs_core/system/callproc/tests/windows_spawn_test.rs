use super::*;

#[test]
fn windows_forward_slash_cmd_exe_runs_without_argv0_switch_mangling() {
    let mut cmd = ChildCommand::new("c:/windows/system32/cmd.exe");
    cmd.args(["/c", "echo hi"])
        .stdout(ChildStdio::Piped)
        .stderr(ChildStdio::Piped);
    let output = cmd
        .spawn()
        .expect("spawn cmd.exe with forward-slash path")
        .wait_with_output()
        .expect("collect cmd.exe output");
    assert!(
        output.status.success(),
        "cmd.exe failed: status={:?} stdout={:?} stderr={:?}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "hi");
}
