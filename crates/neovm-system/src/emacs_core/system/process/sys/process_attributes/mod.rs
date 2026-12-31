//! Host process introspection for `list-system-processes` and
//! `process-attributes` (per-facility platform module).
//!
//! This is the neomacs analogue of GNU Emacs's `system_process_attributes` /
//! `list_system_processes` in `sysdep.c`: Darwin reads process state through
//! its typed libproc/sysctl API ([`macos`]), while Linux and other hosts read
//! `/proc` ([`procfs`]). The parent `process` module converts raw snapshots
//! into the Lisp `process-attributes` alist.

use std::cfg_select;

use neovm_value::foreign_bytes::ForeignBytes;

cfg_select! {
    target_os = "macos" => {
        mod macos;
        pub(crate) use macos::*;
    }
    _ => {
        mod procfs;
        pub(crate) use procfs::*;
    }
}

pub(crate) fn user_name(uid: u32) -> Option<ForeignBytes> {
    neovm_value::system_vocab::posix_lookup::lookup_user_name(uid)
}

pub fn group_name(gid: u32) -> Option<ForeignBytes> {
    neovm_value::system_vocab::posix_lookup::lookup_group_name(gid)
}
