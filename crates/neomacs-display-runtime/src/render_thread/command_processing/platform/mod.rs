use std::cfg_select;

cfg_select! {
    target_os = "linux" => {
        mod linux;
        pub(super) use linux::{
            flush_and_report_selections, handle_clipboard, pop_deferred_command,
            prepare_command_processing, prepare_held_clipboard, retry_pending_selections,
        };
    }
    target_os = "macos" => {
        mod macos;
        pub(super) use macos::{
            flush_and_report_selections, handle_clipboard, pop_deferred_command,
            prepare_command_processing, prepare_held_clipboard, retry_pending_selections,
        };
    }
    _ => {
        mod unsupported;
        pub(super) use unsupported::{
            flush_and_report_selections, handle_clipboard, pop_deferred_command,
            prepare_command_processing, prepare_held_clipboard, retry_pending_selections,
        };
    }
}
