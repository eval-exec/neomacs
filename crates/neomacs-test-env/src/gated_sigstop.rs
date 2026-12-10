/// Shared stopper for the SIGCHLD gate rows.
///
/// The shell prints `READY`, then stops only if `read` got a line. A test
/// that aborts before writing `go\n` closes stdin, `read` fails, and the
/// child exits instead of remaining stopped.
pub fn shell() -> &'static str {
    include_str!("gated_sigstop_shell.txt").trim_end()
}
