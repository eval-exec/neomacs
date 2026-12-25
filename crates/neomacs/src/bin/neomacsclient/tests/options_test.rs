use super::*;
use std::ffi::OsString;
use std::time::Duration;

fn parse(args: &[&str]) -> Result<Options, String> {
    parse_options("neomacsclient", args.iter().copied().map(OsString::from))
}

#[test]
fn bundled_short_flags_nc_and_cn_enable_nowait_and_create_frame() {
    for flag in ["-nc", "-cn"] {
        let opts = parse(&[flag, "one_file.txt"]).unwrap_or_else(|err| {
            panic!("{flag} must parse as bundled short flags: {err}");
        });
        assert!(opts.nowait, "{flag} must set nowait");
        assert_eq!(
            opts.frame,
            FrameRequest::NewGraphical,
            "{flag} must request a new graphical frame"
        );
        assert_eq!(opts.args, vec!["one_file.txt"]);
    }
}

#[test]
fn bundled_short_flags_combine_arbitrary_no_arg_options() {
    let opts = parse(&["-nque", "(+ 1 2)"]).expect("-nque must parse");
    assert!(opts.nowait);
    assert!(opts.quiet);
    assert!(opts.suppress_output);
    assert!(opts.eval);
    assert_eq!(opts.frame, FrameRequest::Current);
    assert_eq!(opts.args, vec!["(+ 1 2)"]);

    let opts = parse(&["-nt", "file.txt"]).expect("-nt must parse");
    assert!(opts.nowait);
    assert_eq!(opts.frame, FrameRequest::NewTty);

    let opts = parse(&["-cr", "file.txt"]).expect("-cr must parse");
    assert_eq!(opts.frame, FrameRequest::Reuse);

    let opts = parse(&["-rc", "file.txt"]).expect("-rc must parse");
    assert_eq!(opts.frame, FrameRequest::Reuse);

    let opts = parse(&["-tc", "file.txt"]).expect("-tc must keep NewTty");
    assert_eq!(opts.frame, FrameRequest::NewTty);
}

#[test]
fn nw_stays_tty_while_trailing_value_parses_as_nowait_plus_timeout() {
    // Attested GNU Emacs 31.1 oracle (`getopt_long_only`):
    // - Exact `-nw` and `--nw` select `--tty` (nowait stays false).
    // - `-nw5` is not a long option, so it falls back to `-n` + `-w 5`.
    // - `-nwc` falls back to `-n` + `-w c` (invalid timeout).
    // - `-cnw -s /sock` falls back to `-c` + `-n` + `-w -s` (invalid timeout).
    for flag in ["-nw", "--nw"] {
        let opts = parse(&[flag, "file.txt"]).unwrap_or_else(|err| panic!("{flag}: {err}"));
        assert_eq!(opts.frame, FrameRequest::NewTty);
        assert!(!opts.nowait, "{flag} must not set nowait");
    }

    let opts = parse(&["-nw5", "file.txt"]).expect("-nw5 must parse as -n -w 5");
    assert!(opts.nowait);
    assert_eq!(opts.frame, FrameRequest::Current);
    assert_eq!(opts.timeout, Some(Duration::from_secs(5)));
    assert_eq!(opts.args, vec!["file.txt"]);

    let err = parse(&["-nwc", "file.txt"]).expect_err("-nwc must reject invalid timeout \"c\"");
    assert_eq!(err, "Invalid timeout: \"c\"");

    let err = parse(&["-cnw", "-s", "/tmp/sock", "file.txt"])
        .expect_err("-cnw must consume next arg as -w timeout");
    assert_eq!(err, "Invalid timeout: \"-s\"");
}

#[test]
fn short_value_options_accept_attached_or_separate_values_and_clustering() {
    let opts = parse(&["-ncs/tmp/my.sock", "file.txt"]).expect("-ncs<val> must parse");
    assert!(opts.nowait);
    assert_eq!(opts.frame, FrameRequest::NewGraphical);
    assert_eq!(opts.socket_name.as_deref(), Some("/tmp/my.sock"));
    assert_eq!(opts.args, vec!["file.txt"]);

    let opts = parse(&["-ncs", "/tmp/my.sock", "file.txt"]).expect("-ncs <val> must parse");
    assert!(opts.nowait);
    assert_eq!(opts.frame, FrameRequest::NewGraphical);
    assert_eq!(opts.socket_name.as_deref(), Some("/tmp/my.sock"));

    let opts = parse(&[
        "-f/tmp/server",
        "-a/bin/true",
        "-w12",
        "-T/ssh:host:",
        "-d:1",
        "-F((width . 80))",
        "file.txt",
    ])
    .expect("attached short option values must parse");
    assert_eq!(opts.server_file.as_deref(), Some("/tmp/server"));
    assert_eq!(opts.alternate_editor.as_deref(), Some("/bin/true"));
    assert_eq!(opts.timeout, Some(Duration::from_secs(12)));
    assert_eq!(opts.tramp_prefix.as_deref(), Some("/ssh:host:"));
    assert_eq!(opts.display.as_deref(), Some(":1"));
    assert_eq!(opts.frame_parameters.as_deref(), Some("((width . 80))"));
    assert_eq!(opts.args, vec!["file.txt"]);
}

#[test]
fn single_dash_long_options_and_double_dash_terminator_match_gnu() {
    let opts = parse(&[
        "-create-frame",
        "-no-wait",
        "-socket-name=/tmp/sock",
        "--",
        "-nc",
        "-",
    ])
    .expect("single-dash long options and -- must parse");
    assert!(opts.nowait);
    assert_eq!(opts.frame, FrameRequest::NewGraphical);
    assert_eq!(opts.socket_name.as_deref(), Some("/tmp/sock"));
    assert_eq!(opts.args, vec!["-nc", "-"]);
}

#[test]
fn invalid_or_incomplete_short_clusters_report_errors() {
    let err = parse(&["-nx", "file.txt"]).expect_err("-nx must fail");
    assert!(
        err.contains("invalid option -- 'x'"),
        "unexpected error for -nx: {err}"
    );

    let err = parse(&["-ncs"]).expect_err("-ncs without argument must fail");
    assert!(
        err.contains("option requires an argument -- 's'"),
        "unexpected error for -ncs: {err}"
    );

    let err = parse(&["--no-wait=1"]).expect_err("--no-wait=1 must fail");
    assert!(
        err.contains("doesn't allow an argument"),
        "unexpected error for --no-wait=1: {err}"
    );
}

#[test]
fn version_and_help_flags_work_standalone_or_bundled() {
    for args in [vec!["-V"], vec!["--version"], vec!["-version"], vec!["-nV"]] {
        let action = parse_cli("neomacsclient", args.iter().copied().map(OsString::from)).unwrap();
        assert_eq!(action, ClientAction::ShowVersion, "{args:?}");
    }

    for args in [vec!["-H"], vec!["--help"], vec!["-help"], vec!["-cH"]] {
        let action = parse_cli("neomacsclient", args.iter().copied().map(OsString::from)).unwrap();
        assert_eq!(action, ClientAction::ShowHelp, "{args:?}");
    }
}
