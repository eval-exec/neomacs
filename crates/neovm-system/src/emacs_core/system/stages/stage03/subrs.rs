//! W-REG R1 stage 03: core manifest lines 344-655 (set-visited-file-modtime .. process-buffer).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{
    FixedMin1, FixedMin2, FixedMin3, FixedMin4, NativeFn, SubrArity, SubrSpec,
};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("set-visited-file-modtime", |ctx, a0| crate::emacs_core::fileio::builtin_set_visited_file_modtime_slice(ctx, &[a0]), FixedMin1::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("print--preprocess", |ctx, a0| crate::emacs_core::process::builtin_print_preprocess_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("format-network-address", |ctx, a0, a1| crate::emacs_core::process::builtin_format_network_address_slice(ctx, &[a0, a1]), FixedMin2::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("network-interface-list", |ctx, a0, a1| crate::emacs_core::process::builtin_network_interface_list(ctx, &[a0, a1]), FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("network-interface-info", |ctx, a0| crate::emacs_core::process::builtin_network_interface_info(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("signal-names", |ctx| crate::emacs_core::process::builtin_signal_names(ctx, &[]))),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4("accept-process-output", |ctx, a0, a1, a2, a3| crate::emacs_core::process::builtin_accept_process_output_slice(ctx, &[a0, a1, a2, a3]), FixedMin4::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("list-system-processes", |ctx| crate::emacs_core::process::builtin_list_system_processes(ctx, &[]))),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("num-processors", |ctx, a0| crate::emacs_core::process::builtin_num_processors(ctx, &[a0]), FixedMin1::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "make-process",
            NativeFn::ContextSlice(crate::emacs_core::process::builtin_make_process_slice),
            SubrArity::new(0, None),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "make-network-process",
            NativeFn::ContextSlice(crate::emacs_core::process::builtin_make_network_process_slice),
            SubrArity::new(0, None),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4("neomacs-open-tls-stream", |ctx, a0, a1, a2, a3| crate::emacs_core::process::builtin_neomacs_open_tls_stream_slice(ctx, &[a0, a1, a2, a3]), FixedMin4::Four)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("neomacs-tls-available-p", |_ctx| { let args = &[][..]; crate::emacs_core::tls::builtin_neomacs_tls_available_p(args) })),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "make-pipe-process",
            NativeFn::ContextSlice(crate::emacs_core::process::builtin_make_pipe_process),
            SubrArity::new(0, None),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("gnutls-boot", |ctx, a0, a1, a2| crate::emacs_core::process::builtin_gnutls_boot(ctx, &[a0, a1, a2]), FixedMin3::Three)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "make-serial-process",
            NativeFn::ContextSlice(crate::emacs_core::process::builtin_make_serial_process),
            SubrArity::new(0, None),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "serial-process-configure",
            NativeFn::ContextSlice(crate::emacs_core::process::builtin_serial_process_configure),
            SubrArity::new(0, None),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "call-process",
            NativeFn::ContextSlice(crate::emacs_core::process::builtin_call_process_slice),
            SubrArity::new(1, None),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "call-process-region",
            NativeFn::ContextSlice(crate::emacs_core::process::builtin_call_process_region_slice),
            SubrArity::new(3, None),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("continue-process", |ctx, a0, a1| crate::emacs_core::process::builtin_continue_process_slice(ctx, &[a0, a1]), FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("delete-process", |ctx, a0| crate::emacs_core::process::builtin_delete_process_slice(ctx, &[a0]), FixedMin1::Zero))
            .interactive(
                neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::Form(
                    neovm_eval::emacs_core::builtins::delete_process_interactive_spec,
                ),
            ),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("interrupt-process", |ctx, a0, a1| crate::emacs_core::process::builtin_interrupt_process(ctx, &[a0, a1]), FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("kill-process", |ctx, a0, a1| crate::emacs_core::process::builtin_kill_process(ctx, &[a0, a1]), FixedMin2::Zero))
            .interactive(
                neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::Form(
                    neovm_eval::emacs_core::builtins::kill_process_interactive_spec,
                ),
            ),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("quit-process", |ctx, a0, a1| crate::emacs_core::process::builtin_quit_process(ctx, &[a0, a1]), FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("signal-process", |ctx, a0, a1, a2| crate::emacs_core::process::builtin_signal_process(ctx, &[a0, a1, a2]), FixedMin3::Two))
            .interactive(
                neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::Form(
                    neovm_eval::emacs_core::builtins::signal_process_interactive_spec,
                ),
            ),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("stop-process", |ctx, a0, a1| crate::emacs_core::process::builtin_stop_process(ctx, &[a0, a1]), FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("get-process", |ctx, a0| crate::emacs_core::process::builtin_get_process(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("get-buffer-process", |ctx, a0| crate::emacs_core::process::builtin_get_buffer_process(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-attributes", |ctx, a0| crate::emacs_core::process::builtin_process_attributes(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("processp", |ctx, a0| crate::emacs_core::process::builtin_processp(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-id", |ctx, a0| crate::emacs_core::process::builtin_process_id(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-command", |ctx, a0| crate::emacs_core::process::builtin_process_command(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("process-contact", |ctx, a0, a1, a2| crate::emacs_core::process::builtin_process_contact_slice(ctx, &[a0, a1, a2]), FixedMin3::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-filter", |ctx, a0| crate::emacs_core::process::builtin_process_filter_slice(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-process-filter", |ctx, a0, a1| crate::emacs_core::process::builtin_set_process_filter_slice(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-sentinel", |ctx, a0| crate::emacs_core::process::builtin_process_sentinel(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-process-sentinel", |ctx, a0, a1| crate::emacs_core::process::builtin_set_process_sentinel_slice(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-coding-system", |ctx, a0| crate::emacs_core::process::builtin_process_coding_system(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-datagram-address", |ctx, a0| crate::emacs_core::process::builtin_process_datagram_address(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-process-buffer", |ctx, a0, a1| crate::emacs_core::process::builtin_set_process_buffer(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-process-thread", |ctx, a0, a1| crate::emacs_core::process::builtin_set_process_thread(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("set-process-window-size", |ctx, a0, a1, a2| crate::emacs_core::process::builtin_set_process_window_size(ctx, &[a0, a1, a2]), FixedMin3::Three)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("process-tty-name", |ctx, a0, a1| crate::emacs_core::process::builtin_process_tty_name(ctx, &[a0, a1]), FixedMin2::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-plist", |ctx, a0| crate::emacs_core::process::builtin_process_plist(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("set-process-plist", |ctx, a0, a1| crate::emacs_core::process::builtin_set_process_plist(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-mark", |ctx, a0| crate::emacs_core::process::builtin_process_mark(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-type", |ctx, a0| crate::emacs_core::process::builtin_process_type(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-thread", |ctx, a0| crate::emacs_core::process::builtin_process_thread(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-running-child-p", |ctx, a0| crate::emacs_core::process::builtin_process_running_child_p(ctx, &[a0]), FixedMin1::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("process-send-region", |ctx, a0, a1, a2| crate::emacs_core::process::builtin_process_send_region(ctx, &[a0, a1, a2]), FixedMin3::Three)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-send-eof", |ctx, a0| crate::emacs_core::process::builtin_process_send_eof(ctx, &[a0]), FixedMin1::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("process-send-string", |ctx, a0, a1| crate::emacs_core::process::builtin_process_send_string(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-status", |ctx, a0| crate::emacs_core::process::builtin_process_status(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-exit-status", |ctx, a0| crate::emacs_core::process::builtin_process_exit_status(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("process-list", |ctx| crate::emacs_core::process::builtin_process_list(ctx, &[]))),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-name", |ctx, a0| crate::emacs_core::process::builtin_process_name(ctx, &[a0]), FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("process-buffer", |ctx, a0| crate::emacs_core::process::builtin_process_buffer(ctx, &[a0]), FixedMin1::One)),
}
