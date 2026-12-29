//! Every general CLI integration suite in one test binary.
//!
//! Each former per-file binary linked the crate dependency closure again;
//! nextest runs every test in its own process, so one binary is equivalent
//! at run time.

#[path = "argv_parity.rs"]
mod argv_parity;

#[path = "batch_startup.rs"]
mod batch_startup;

#[path = "jit_observability.rs"]
mod jit_observability;

#[path = "fatal_signals.rs"]
mod fatal_signals;

#[path = "tty_hangup.rs"]
mod tty_hangup;

#[path = "main_stack_overflow.rs"]
mod main_stack_overflow;

#[path = "neomacsclient_cli.rs"]
mod neomacsclient_cli;

#[path = "restart_emacs.rs"]
mod restart_emacs;

#[path = "tcp_server_lifecycle.rs"]
mod tcp_server_lifecycle;
