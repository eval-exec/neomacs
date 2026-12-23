//! Stable `emacs_core` module roots moved from the core crate.

#[path = "system/platform/c_features/mod.rs"]
pub mod c_features;
#[path = "system/callproc/mod.rs"]
pub mod callproc;
#[path = "system/cloexec_pipe.rs"]
pub(crate) mod cloexec_pipe;
#[path = "system/platform/cus_start_platform_vars/mod.rs"]
pub mod cus_start_platform_vars;
#[path = "system/dbusbind/mod.rs"]
pub mod dbusbind;
#[path = "system/dynamic_module/mod.rs"]
pub mod dynamic_module;
#[path = "system/environment/mod.rs"]
pub mod environment;
#[path = "system/errno/mod.rs"]
pub mod errno;
#[path = "system/fileio/mod.rs"]
pub mod fileio;
#[path = "system/filelock/mod.rs"]
pub mod filelock;
#[cfg(unix)]
#[path = "system/foreign_fn.rs"]
pub(crate) mod foreign_fn;
#[path = "system/host_input.rs"]
pub mod host_input;
#[path = "system/os_signal/mod.rs"]
pub mod os_signal;
#[path = "system/path_exec/mod.rs"]
pub mod path_exec;
#[path = "system/perf_trace/mod.rs"]
pub mod perf_trace;
#[path = "system/platform/platform_facts.rs"]
pub mod platform_facts;
#[path = "system/post_image_init/mod.rs"]
pub mod post_image_init;
#[path = "system/process/mod.rs"]
pub mod process;
#[path = "system/shell_file_name/mod.rs"]
pub mod shell_file_name;
#[path = "system/sqlite/mod.rs"]
pub mod sqlite;
// W-REG R1: ordered SYSTEM registration stages.  Core's C14 manifest calls
// `stages::register_subrs(ctx, SubrSegment::Variant)` at the recorded
// positions; the batches stay crate-private.
#[path = "system/stages/mod.rs"]
pub mod stages;
#[path = "system/timefns/mod.rs"]
pub mod timefns;
#[path = "system/timer/mod.rs"]
pub mod timer;
#[path = "system/tls/mod.rs"]
pub mod tls;
#[path = "system/platform/w32/mod.rs"]
pub mod w32;
#[path = "system/wait/mod.rs"]
pub mod wait;
