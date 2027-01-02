//! System vocabulary moved down from core for the stage-4 eval split (W1/E3).
//!
//! Pure std data and helpers with no evaluator, display, or host authority:
//! the errno boundary, platform facts, the C-feature table, path_exec, the
//! `sleep-for` wait vocabulary, the reader/command-loop input vocabulary, the
//! pure file-name conversions, the Windows process/file identity query and
//! startup constants.  Core keeps every historical module path as a re-export
//! in `neovm-core`.

pub mod c_features;
pub mod errno;
pub mod file_names;
pub mod host_path;
pub mod input;
pub mod path_exec;
pub mod platform;
pub mod platform_facts;
pub mod posix_lookup;
pub mod privilege_window;
pub mod time;
pub mod w32_env;
#[cfg(windows)]
pub mod w32_security;

/// Linux-hosted source guard. `w32_security` itself is `cfg(windows)`.
#[cfg(test)]
mod privilege_last_error_guard;
