//! Process builtins: the `builtin_*` subr handlers for process creation, signals, I/O, and status, both the eval-dependent set and the pure (no-evaluator) tail (GNU src/process.c DEFUNs).
//!
//! Moved out of `mod.rs` unchanged; a child module so it keeps the
//! parent's view of its private items (`use super::*`).

use super::reap::ChildOwnershipIo;
use super::types::SystemProcessInternalExt;
use super::*;
use crate::emacs_core::process::{ChildPipePollerExt, SystemProcessExt};
#[cfg(not(target_os = "macos"))]
use crate::emacs_core::timefns::{LispTimeOutput, lisp_time_output_from_context};
use crate::emacs_core::wait::WaitContextExt;
#[cfg(not(target_os = "macos"))]
use malachite::integer::Integer;
use neovm_eval::emacs_core::eval::data::process_state::StatusChangeSite;
use neovm_value::tagged::value::SymbolMode;

/// GNU's `CURRENT-GROUP` argument for `interrupt-process`, `quit-process`
/// and `stop-process` (`src/process.c:7100-7138`).  Non-nil asks for the
/// terminal's current foreground group, which GNU reaches by typing the
/// control character down the pty; nil keeps `kill (- p->pid, signo)`.
fn process_signal_recipient(args: &[Value]) -> ProcessSignalRecipient {
    if args.get(1).is_some_and(|value| !value.is_nil()) {
        ProcessSignalRecipient::CurrentTerminalGroup
    } else {
        ProcessSignalRecipient::ProcessGroup
    }
}

/// (internal-default-interrupt-process &optional PROCESS CURRENT-GROUP) -> process-or-nil
#[doc(hidden)]
pub(crate) fn builtin_internal_default_interrupt_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (processes, buffers) = eval.processes_and_buffer_view_mut();
    builtin_internal_default_interrupt_process_impl(processes, &buffers, args)
}

pub(crate) fn builtin_internal_default_interrupt_process_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("internal-default-interrupt-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let (id, ret) =
        resolve_optional_process_with_explicit_return_in_state(processes, buffers, args.first())?;
    check_process_is_real_subprocess(processes, id)?;
    let recipient = process_signal_recipient(&args);
    if let Some(proc) = processes.get_mut(id) {
        #[cfg(unix)]
        let _ = signal_process_or_unbacked_success(proc, libc::SIGINT, recipient);
    }
    Ok(ret)
}

/// (internal-default-signal-process PROCESS SIGNAL &optional CURRENT-GROUP) -> int-or-nil
#[doc(hidden)]
pub(crate) fn builtin_internal_default_signal_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (processes, buffers) = eval.processes_and_buffer_view_mut();
    builtin_internal_default_signal_process_impl(processes, &buffers, args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_internal_default_signal_process_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("internal-default-signal-process", &args, 2)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("internal-default-signal-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    match resolve_signal_process_target_in_state(processes, buffers, args.first())? {
        SignalProcessTarget::Process(id) => {
            // Early child status: GNU's async handler has already reaped an
            // exited child, so `p->alive` is 0 and `process_send_signal`
            // returns -1 without a kill. Record the same before signalling.
            processes.reap_observed_child(id);
            // `get_any_mut`, not `get_mut`: GNU's `CHECK_PROCESS` +
            // `XPROCESS (process)->pid` (src/process.c:7379-7382) checks
            // `pid <= 0` BEFORE validating `sigcode` (:7385-7397).
            if let Some(proc) = processes.get_any_mut(id)
                && proc.kind != ProcessKind::Real
            {
                return Err(signal_cannot_signal_process(proc));
            }
            let signal_num = parse_signal_number(&args[1])?;
            if let Some(proc) = processes.get_any_mut(id) {
                return Ok(Value::fixnum(signal_process_or_unbacked_success(
                    proc,
                    signal_num.into(),
                    ProcessSignalRecipient::ImmediateProcess,
                ) as i64));
            }
            Ok(Value::fixnum(-1))
        }
        SignalProcessTarget::MissingNamedProcess => Ok(Value::NIL),
        SignalProcessTarget::Pid(pid) => {
            let signal_num = parse_signal_number(&args[1])?;
            // A numeric pid that names one of this World's live children is
            // reaped first, matching the handler: after the reap `kill` sees
            // no process and returns -1, as GNU does.
            if let Some(id) = processes.process_with_os_pid(pid) {
                processes.reap_observed_child(id);
            }
            Ok(Value::fixnum(
                sys::send_signal(pid, signal_num.into()) as i64
            ))
        }
    }
}

pub(super) fn process_mark_insert_emacs_byte_pos(
    buffers: &BufferManager,
    buf_id: BufferId,
    mark: Value,
) -> EmacsBytePos {
    match neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(buffers, &mark) {
        Ok(pos) => buffers
            .get(buf_id)
            .map(|b| b.lisp_pos_to_full_buffer_emacs_byte_pos(LispCharPos1::new(pos)))
            .unwrap_or(EmacsBytePos::ZERO),
        Err(_) => buffers
            .get(buf_id)
            .map(|b| b.full_emacs_byte_range().end())
            .unwrap_or(EmacsBytePos::ZERO),
    }
}

pub(super) fn adjusted_process_output_point(
    old_point: EmacsBytePos,
    insert_pos: EmacsBytePos,
    inserted_len: EmacsByteLen,
) -> EmacsBytePos {
    if old_point >= insert_pos {
        old_point.add_len(inserted_len)
    } else {
        old_point
    }
}

/// The two GNU-owned writes performed by the default process callbacks.
///
/// The variants deliberately encode the observable current-buffer contract:
/// calling `internal-default-process-filter` directly leaves the process
/// buffer current, while the default sentinel restores its caller's buffer.
/// Keeping that distinction in an enum makes adding a third, accidentally
/// ambiguous write policy a compile-time decision instead of another boolean.
pub(super) enum DefaultProcessBufferInsertion<'a> {
    Output(&'a LispString),
    StatusMessage(&'a str),
}

impl DefaultProcessBufferInsertion<'_> {
    pub(super) fn restores_callers_current_buffer(&self) -> bool {
        matches!(self, Self::StatusMessage(_))
    }

    pub(super) fn fallback_byte_len(&self) -> usize {
        match self {
            Self::Output(text) => text.sbytes(),
            Self::StatusMessage(text) => text.len(),
        }
    }
}

/// Insert one default process callback payload at the process marker.
///
/// This is the NeoVM counterpart of GNU's process-buffer insertion state
/// machine in `read_process_output_before_insert` /
/// `read_process_output_after_insert` and
/// `internal-default-process-sentinel` (`src/process.c`).  The module owns the
/// target-buffer switch, read-only override, point adjustment, marker advance,
/// and callback-specific current-buffer restoration as one deep operation.
pub(super) fn insert_default_process_buffer_payload(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    id: ProcessId,
    insertion: DefaultProcessBufferInsertion<'_>,
) -> EvalResult {
    let (buffer, mark) = match eval.processes().get_any(id) {
        Some(process) => (process.buffer, process.mark),
        None => return Ok(Value::NIL),
    };
    let Some(buffer_id) = buffer.as_buffer_id() else {
        return Ok(Value::NIL);
    };
    if eval.edit.buffers.get(buffer_id).is_none() {
        return Ok(Value::NIL);
    }

    let saved_current = insertion
        .restores_callers_current_buffer()
        .then(|| eval.edit.buffers.current_buffer_id())
        .flatten();
    eval.set_current_buffer_unrecorded(buffer_id)?;

    let insert_pos = process_mark_insert_emacs_byte_pos(&eval.edit.buffers, buffer_id, mark);
    let saved_point = eval
        .edit
        .buffers
        .get(buffer_id)
        .map(|buffer| buffer.point_emacs_byte_pos());
    let saved_read_only = eval
        .edit
        .buffers
        .get(buffer_id)
        .map(|buffer| buffer.get_read_only());

    if let Some(buffer) = eval.edit.buffers.get_mut(buffer_id) {
        buffer.set_read_only_value(false);
    }
    let _ = eval
        .edit
        .buffers
        .goto_buffer_emacs_byte_pos(buffer_id, insert_pos);

    let fallback_byte_len = insertion.fallback_byte_len();
    match insertion {
        DefaultProcessBufferInsertion::Output(text) => {
            let change =
                neovm_edit::emacs_core::editfns::text_change_for_empty_insertion_at_emacs_byte_pos(
                    &eval.edit.buffers,
                    buffer_id,
                    insert_pos,
                    neovm_edit::emacs_core::editfns::lisp_string_text_extent(text),
                )?;
            let permit = neovm_edit::emacs_core::editfns::signal_before_text_change(eval, change)?;
            neovm_edit::emacs_core::editfns::ModificationLease::insert_storage_before_markers(
                &mut eval.edit.buffers,
                &permit,
                text,
            );
            neovm_edit::emacs_core::editfns::signal_after_text_change(eval, change)?;
        }
        DefaultProcessBufferInsertion::StatusMessage(text) => {
            let _ = eval.edit.buffers.insert_process_status(buffer_id, text);
        }
    }

    let new_mark = eval
        .edit
        .buffers
        .get(buffer_id)
        .map(|buffer| buffer.point_emacs_byte_pos())
        .unwrap_or(insert_pos.add_len(EmacsByteLen::new(fallback_byte_len)));

    if let (Some(buffer), Some(read_only)) = (eval.edit.buffers.get_mut(buffer_id), saved_read_only)
    {
        buffer.set_read_only_value(read_only);
    }

    let inserted_len = EmacsByteLen::new(new_mark.get().saturating_sub(insert_pos.get()));
    if let Some(old_point) = saved_point {
        let adjusted_point = adjusted_process_output_point(old_point, insert_pos, inserted_len);
        let _ = eval
            .edit
            .buffers
            .goto_buffer_emacs_byte_pos(buffer_id, adjusted_point);
    }

    let (processes, mut buffers) = eval.processes_and_buffer_view_mut();
    if let Some(process) = processes.get_any_mut(id) {
        let new_mark_pos = buffers
            .get(buffer_id)
            .map(|buffer| Value::fixnum(buffer.emacs_byte_pos_to_lisp_char_pos(new_mark).as_i64()))
            .unwrap_or(Value::NIL);
        neovm_edit::emacs_core::marker::builtin_set_marker_in_view(
            &mut buffers,
            &[process.mark, new_mark_pos, process.buffer],
        )?;
    }

    if let Some(saved_buffer_id) = saved_current {
        eval.restore_current_buffer_if_live(saved_buffer_id);
    }

    // GNU `read_process_output_after_insert` (`src/process.c:6395`) raises
    // global `update_mode_lines = 23` after default process buffer insertion.
    eval.request_mode_line_update(neovm_eval::emacs_core::eval::ModeLineUpdateTarget::AllBuffers);

    Ok(Value::NIL)
}

/// (internal-default-process-filter PROCESS STRING) -> nil
///
/// When no custom filter is set, insert output into the process's associated
/// buffer at the process mark position (or end of buffer when mark is None).
/// This matches GNU Emacs's `internal-default-process-filter` behavior.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_internal_default_process_filter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("internal-default-process-filter", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(&eval.processes(), &args[0])?;
    let text = match args[1].as_lisp_string() {
        Some(text) => text.clone(),
        None => return Err(signal_wrong_type_string(args[1])),
    };
    if text.is_empty() {
        return Ok(Value::NIL);
    }

    // GNU `read_process_output_before_insert` (src/process.c) makes the PROCESS
    // buffer current before touching anything: `Fset_buffer (p->buffer)`. Every
    // check the insertion then runs -- above all the read-only barf in
    // `prepare_to_modify_buffer` -- therefore tests the buffer being written, not
    // whatever buffer happened to be current when output arrived.
    //
    // Without it, a filter called while an unrelated read-only buffer is current
    // signals `buffer-read-only' for THAT buffer: magit-blame calls this filter
    // with the blamed (read-only) source buffer current, so every blame chunk
    // errored and no blame information ever appeared (neomacs#192).
    //
    // GNU does not restore the current buffer here either; its caller
    // (`read_process_output`) unwinds it, which
    // `run_async_process_callback_preserving_state` mirrors.
    insert_default_process_buffer_payload(eval, id, DefaultProcessBufferInsertion::Output(&text))
}

/// (internal-default-process-sentinel PROCESS STRING) -> nil
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_internal_default_process_sentinel(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("internal-default-process-sentinel", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(&eval.processes(), &args[0])?;
    let msg = expect_string_strict(&args[1])?;

    let (name, status_symbol) = match eval.processes().get_any(id) {
        Some(process) => (
            process_name_runtime(process.name),
            ProcessStatusSymbol::from_status_value(process.status),
        ),
        None => return Err(signal_wrong_type_processp(args[0])),
    };

    if status_symbol == Some(ProcessStatusSymbol::Run) {
        return Ok(Value::NIL);
    }

    let text = format!("\nProcess {name} {msg}");
    insert_default_process_buffer_payload(
        eval,
        id,
        DefaultProcessBufferInsertion::StatusMessage(&text),
    )
}

/// (gnutls-boot PROCESS TYPE PROPLIST) -> t or error
///
/// Upgrade a network process to TLS through the GNU-compatible `gnutls-boot` API.
/// PROCESS must be a network process with an open TCP socket.
/// TYPE is the credential type.  PROPLIST is a keyword plist; `:hostname`
/// supplies SNI and certificate hostname validation, while `:trustfiles`
/// supplies additional PEM trust anchors.
#[doc(hidden)]
pub(crate) fn builtin_gnutls_boot(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("gnutls-boot", &args, 3)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(&eval.processes(), &args[0])?;
    let parameters = parse_gnutls_boot_parameters(eval, args[1], args[2])?;
    // GNU `Fgnutls_boot` (`src/gnutls.c:2083`) calls `emacs_gnutls_deinit`
    // before allocating fresh credentials on any process that already has an
    // active TLS session (both stage 9 `Ready` and stage 8 non-blocking
    // `HandshakeTried`).  Never tear down a `BlockingOnStack` handshake so a
    // recursive `gnutls-boot` from a timer/filter cannot corrupt an outer
    // synchronous `finish_process_tls_handshake`.
    if eval.processes().get(id).is_some_and(|proc| {
        proc.live_io().tls_stream().is_some()
            && proc.tls_handshake_owner() != TlsHandshakeOwner::BlockingOnStack
    }) {
        deinit_process_tls(eval.processes_mut(), id)?;
    }

    // GNU `emacs_gnutls_handshake` (`src/gnutls.c:634`) runs non-blocking when
    // the network process was created with `:nowait t` and `gnutls-boot` was
    // NOT passed a non-nil `:complete-negotiation`.
    let is_non_blocking = !parameters.complete_negotiation
        && eval.processes().get(id).is_some_and(|proc| {
            process_contact_plist_get(proc.childp, ProcessKeyword::Nowait.value()).is_truthy()
        });

    if is_non_blocking {
        let has_pending_connect = eval
            .processes()
            .get(id)
            .is_some_and(|proc| proc.live_io().pending_network_connect().is_some());
        begin_process_tls::<RustlsBackend>(
            eval.processes_mut(),
            id,
            &parameters.client,
            TlsHandshakeOwner::NonBlockingAsync,
            "gnutls-boot",
            signal_gnutls_boot_error,
        )?;
        // GNU `src/process.c:5438-5439`: while a `:nowait` TCP connect is still
        // pending (`NON_BLOCKING_CONNECT_FD`), do not start TLS handshake I/O;
        // keep writable interest armed and return `gnutls-e-again`.
        if has_pending_connect {
            eval.processes()
                .set_tls_handshake_interest(id, Some(TlsHandshakeInterest::Writable));
            return Ok(Value::symbol("gnutls-e-again"));
        }
        let progress = {
            let proc = eval
                .processes_mut()
                .get_mut(id)
                .ok_or_else(|| signal("error", vec![Value::string("Process not found")]))?;
            let stream = proc.live_io_mut().tls_stream_mut().ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("TLS connection closed during negotiation")],
                )
            })?;
            stream.advance_handshake()
        };
        return match progress {
            Ok(TlsHandshakeProgress::Ready) => {
                let accepts_output = {
                    let proc = eval
                        .processes_mut()
                        .get_mut(id)
                        .ok_or_else(|| signal("error", vec![Value::string("Process not found")]))?;
                    proc.gnutls_initstage = GnutlsInitStage::Ready;
                    proc.set_tls_handshake_owner(TlsHandshakeOwner::None);
                    process_filter_accepts_output(proc)
                };
                eval.processes()
                    .set_process_output_read_interest(id, accepts_output);
                eval.processes_mut().flush_process_write_queue(id)?;
                Ok(Value::T)
            }
            Ok(TlsHandshakeProgress::Pending(interest)) => {
                eval.processes()
                    .set_tls_handshake_interest(id, Some(interest));
                Ok(Value::symbol("gnutls-e-again"))
            }
            Err(err) => {
                // GNU `Fgnutls_boot` (`src/gnutls.c:2301-2303`) returns the
                // negative GnuTLS error code directly without closing or
                // deleting the process, leaving initstage at `HandshakeTried`
                // (8) so a subsequent `gnutls-deinit` can still unwrap the
                // underlying socket. Clear ownership and disarm handshake
                // polling so wait loops do not spin on the failed session.
                if let Some(proc) = eval.processes_mut().get_mut(id) {
                    proc.set_tls_handshake_owner(TlsHandshakeOwner::None);
                }
                eval.processes().set_tls_handshake_interest(id, None);
                Ok(Value::fixnum(nonblocking_gnutls_boot_error_code(&err)))
            }
        };
    }

    upgrade_process_to_tls::<RustlsBackend>(
        eval,
        id,
        &parameters.client,
        "gnutls-boot",
        signal_gnutls_boot_error,
    )?;

    Ok(Value::T)
}

#[doc(hidden)]
pub(crate) fn builtin_gnutls_asynchronous_parameters(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("gnutls-asynchronous-parameters", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(&eval.processes(), &args[0])?;
    let proc = eval
        .processes_mut()
        .get_mut(id)
        .ok_or_else(|| signal("error", vec![Value::string("Process not found")]))?;
    proc.gnutls_boot_parameters = args[1];
    Ok(Value::NIL)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_gnutls_bye(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("gnutls-bye", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(&eval.processes(), &args[0])?;
    let proc = eval
        .processes_mut()
        .get_mut(id)
        .ok_or_else(|| signal("error", vec![Value::string("Process not found")]))?;
    let Some(tls_stream) = proc.live_io_mut().tls_stream_mut() else {
        return Ok(Value::NIL);
    };
    match tls_stream.send_close_notify(args[1].is_nil()) {
        Ok(result) => Ok(gnutls_close_notify_result_value(result)),
        Err(err) => Err(signal_process_io("gnutls-bye", None, err)),
    }
}

pub(super) fn deinit_process_tls(processes: &mut ProcessManager, id: ProcessId) -> EvalResult {
    let proc = processes
        .get_mut(id)
        .ok_or_else(|| signal("error", vec![Value::string("Process not found")]))?;
    // GNU `emacs_gnutls_deinit` (`src/gnutls.c:939-977`) strips only the TLS
    // session/credentials and lowers the initstage to `GNUTLS_STAGE_CALLBACKS`
    // when `>= GNUTLS_STAGE_INIT`, leaving the underlying TCP socket open and
    // monitored without flushing pending writes or clearing
    // `gnutls_boot_parameters`.
    //
    // `take_tls_stream` runs `PollRegistration::into_inner` to unregister the
    // TLS handle from the poller before unwrapping the `TcpStream`; restoring
    // `NetworkSocket::TcpStream` and calling `set_process_output_read_interest`
    // re-registers the plaintext socket through the same `PollRegistration`
    // discipline.
    let was_pending_handshake = proc.gnutls_initstage == GnutlsInitStage::HandshakeTried;
    let Some(tls_stream) = proc.live_io_mut().take_tls_stream() else {
        return Ok(Value::NIL);
    };
    let tcp_stream = tls_stream.into_tcp_stream();
    proc.live_io_mut()
        .set_network_socket(Some(NetworkSocket::TcpStream(tcp_stream)));
    proc.set_tls_polling(TlsPolling::Enabled);
    // Data queued while an unverified TLS handshake was pending was intended
    // for encrypted delivery and must never be transmitted in plaintext after
    // stripping TLS.
    if was_pending_handshake {
        proc.write_queue = Value::NIL;
    }
    if i64::from(proc.gnutls_initstage) >= i64::from(GnutlsInitStage::Init) {
        proc.gnutls_initstage = GnutlsInitStage::Callbacks;
    }
    let accepts_output = process_filter_accepts_output(proc);
    processes.set_process_output_read_interest(id, accepts_output);
    Ok(Value::T)
}

#[doc(hidden)]
pub(crate) fn builtin_gnutls_deinit(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("gnutls-deinit", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(&eval.processes(), &args[0])?;
    deinit_process_tls(eval.processes_mut(), id)
}

#[doc(hidden)]
pub(crate) fn builtin_gnutls_get_initstage(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("gnutls-get-initstage", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(&eval.processes(), &args[0])?;
    let proc = eval
        .processes()
        .get_any(id)
        .ok_or_else(|| signal("error", vec![Value::string("Process not found")]))?;
    Ok(Value::fixnum(i64::from(proc.gnutls_initstage)))
}

#[doc(hidden)]
pub(crate) fn builtin_gnutls_peer_status(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("gnutls-peer-status", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(&eval.processes(), &args[0])?;
    let proc = eval
        .processes()
        .get(id)
        .ok_or_else(|| signal("error", vec![Value::string("Process not found")]))?;
    if proc.gnutls_initstage == GnutlsInitStage::Ready {
        Ok(proc
            .live_io()
            .tls_stream()
            .map(|tls| gnutls_peer_status_to_value(&tls.peer_status()))
            .unwrap_or(Value::NIL))
    } else {
        Ok(Value::NIL)
    }
}

/// (neomacs-open-tls-stream NAME BUFFER HOST PORT) -> process
///
/// Open a TCP network process and immediately upgrade it through Neomacs'
/// native TLS backend. This is intentionally separate from GNU's `gnutls-*`
/// API: rustls provides TLS transport, not libgnutls semantics.
#[doc(hidden)]
pub(crate) fn builtin_neomacs_open_tls_stream(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-open-tls-stream", &args, 4)?;
    let host = expect_string_strict(&args[2])?;
    let process = builtin_make_network_process(
        eval,
        &[
            Value::keyword(":name"),
            args[0],
            Value::keyword(":buffer"),
            args[1],
            Value::keyword(":host"),
            args[2],
            Value::keyword(":service"),
            args[3],
        ],
    )?;
    let id = resolve_process_or_wrong_type_any_in_manager(&eval.processes(), &process)?;
    let parameters = TlsClientParameters::default_roots(host);
    upgrade_process_to_tls::<RustlsBackend>(
        eval,
        id,
        &parameters,
        "neomacs-open-tls-stream",
        signal_neomacs_tls_error,
    )?;
    Ok(process)
}

pub(super) fn upgrade_process_to_tls<B: TlsClientBackend>(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    id: ProcessId,
    parameters: &TlsClientParameters,
    operation: &str,
    map_error: fn(TlsBackendError) -> Flow,
) -> Result<(), Flow> {
    begin_process_tls::<B>(
        eval.processes_mut(),
        id,
        parameters,
        TlsHandshakeOwner::BlockingOnStack,
        operation,
        map_error,
    )?;
    eval.finish_process_tls_handshake(id, map_error)
}

pub(super) fn begin_process_tls<B: TlsClientBackend>(
    processes: &mut ProcessManager,
    id: ProcessId,
    parameters: &TlsClientParameters,
    handshake_owner: TlsHandshakeOwner,
    operation: &str,
    map_error: fn(TlsBackendError) -> Flow,
) -> Result<(), Flow> {
    let proc = processes
        .get_mut(id)
        .ok_or_else(|| signal("error", vec![Value::string("Process not found")]))?;

    if proc.kind != ProcessKind::Network {
        return Err(signal(
            "error",
            vec![Value::string(format!("{operation}: not a network process"))],
        ));
    }

    if !matches!(
        proc.live_io().network_socket().map(|s| &**s),
        Some(NetworkSocket::TcpStream(_))
    ) {
        return match proc.live_io().network_socket() {
            Some(_) => Err(signal(
                "error",
                vec![Value::string(format!(
                    "{operation}: process is not a TCP stream"
                ))],
            )),
            None => Err(signal(
                "error",
                vec![Value::string(format!(
                    "{operation}: no socket (already TLS or closed)"
                ))],
            )),
        };
    }

    // `take_network_socket` runs `PollRegistration::into_inner`, deleting the
    // plain TCP socket from its poller before transferring ownership into
    // `B::start_client` (so an `Err` drops an already-unregistered stream).
    let Some(NetworkSocket::TcpStream(tcp_stream)) = proc.live_io_mut().take_network_socket()
    else {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "{operation}: process is not a TCP stream"
            ))],
        ));
    };

    proc.gnutls_initstage = GnutlsInitStage::HandshakeTried;
    let tls_stream = match B::start_client(tcp_stream, parameters) {
        Ok(stream) => stream,
        Err(error) => {
            // TCP ownership has transferred (and was already unregistered from
            // the poller above); a failed configuration cannot leave an
            // apparently live process without any transport.
            processes.delete_process(id);
            return Err(map_error(error));
        }
    };

    let has_pending_connect = proc.live_io().pending_network_connect().is_some();
    proc.live_io_mut().set_tls_stream(Some(tls_stream));
    proc.set_tls_handshake_owner(handshake_owner);
    if has_pending_connect {
        processes.set_tls_handshake_interest(id, Some(TlsHandshakeInterest::Writable));
    } else {
        let accepts_output = process_filter_accepts_output(proc);
        processes.set_process_output_read_interest(id, accepts_output);
    }
    Ok(())
}

fn nonblocking_gnutls_boot_error_code(err: &TlsBackendError) -> i64 {
    match err {
        TlsBackendError::UnexpectedEof => -9, // GNUTLS_E_UNEXPECTED_PACKET_LENGTH
        TlsBackendError::Protocol(_) => -15,  // GNUTLS_E_UNEXPECTED_PACKET
        TlsBackendError::Io(_) => -54,        // GNUTLS_E_PULL_ERROR
        TlsBackendError::InvalidHostname(_)
        | TlsBackendError::TrustFile { .. }
        | TlsBackendError::Connect(_) => -10, // GNUTLS_E_INVALID_SESSION
    }
}

pub(super) fn signal_gnutls_boot_error(err: TlsBackendError) -> Flow {
    match err {
        TlsBackendError::InvalidHostname(_)
        | TlsBackendError::TrustFile { .. }
        | TlsBackendError::Connect(_) => signal("error", vec![Value::string(err.to_string())]),
        TlsBackendError::Protocol(err) => signal(
            "gnutls-error",
            vec![
                Value::fixnum(-15),
                Value::string(format!("TLS handshake: {err}")),
            ],
        ),
        TlsBackendError::UnexpectedEof => signal(
            "gnutls-error",
            vec![
                Value::fixnum(-1),
                Value::string("TLS handshake: unexpected EOF"),
            ],
        ),
        TlsBackendError::Io(err) => signal(
            "gnutls-error",
            vec![
                Value::fixnum(-1),
                Value::string(format!("TLS handshake: {}", err)),
            ],
        ),
    }
}

pub(super) fn signal_neomacs_tls_error(err: TlsBackendError) -> Flow {
    signal("error", vec![Value::string(err.to_string())])
}

#[doc(hidden)]
pub use neovm_eval::emacs_core::print::builtin_print_preprocess;

/// (syntax-propertize--in-process-p) -> nil
/// (window--adjust-process-windows) -> nil
/// (window--process-window-list) -> nil
/// (window-adjust-process-window-size PROCESS WINDOW) -> nil
/// (window-adjust-process-window-size-largest PROCESS WINDOW) -> nil
/// (window-adjust-process-window-size-smallest PROCESS WINDOW) -> nil
/// (format-network-address ADDRESS &optional OMIT-PORT) -> string-or-nil
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_format_network_address(
    _eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_format_network_address_impl(args)
}

pub(crate) fn builtin_format_network_address_impl(args: &[Value]) -> EvalResult {
    expect_min_args("format-network-address", &args, 1)?;
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("format-network-address"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let omit_port = args.get(1).is_some_and(|v| v.is_truthy());
    match args[0].kind() {
        ValueKind::String => Ok(args[0]),
        ValueKind::Nil => Ok(Value::NIL),
        ValueKind::Veclike(VecLikeType::Vector) => {
            let Some(items) = vector_nonnegative_integers(&args[0]) else {
                return Ok(Value::NIL);
            };
            if let Some(ipv4) = format_ipv4_network_address(&items, omit_port) {
                return Ok(Value::string(ipv4));
            }
            if let Some(ipv6) = format_ipv6_network_address(&items, omit_port) {
                return Ok(Value::string(ipv6));
            }
            Ok(Value::NIL)
        }
        ValueKind::Cons => {
            if let ValueKind::Fixnum(family) = args[0].cons_car().kind() {
                return Ok(Value::string(format!("<Family {family}>")));
            }
            Err(signal(
                "error",
                vec![Value::string(
                    "Format specifier doesn't match argument type",
                )],
            ))
        }
        _ => Ok(Value::NIL),
    }
}

/// (network-interface-list &optional FULL FAMILY) -> interface-list
#[doc(hidden)]
pub(crate) fn builtin_network_interface_list(
    _eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_network_interface_list_impl(args)
}

pub(crate) fn builtin_network_interface_list_impl(args: &[Value]) -> EvalResult {
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("network-interface-list"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let full = args.first().is_some_and(|v| v.is_truthy());
    let family = args.get(1).cloned().unwrap_or(Value::NIL);
    let requested_family = if family.is_nil() {
        None
    } else {
        Some(
            NetworkAddressFamily::from_symbol_value(&family).ok_or_else(|| {
                signal("error", vec![Value::string("Unsupported address family")])
            })?,
        )
    };
    let include_ipv4 = requested_family.is_none_or(|family| family == NetworkAddressFamily::Ipv4);
    let include_ipv6 = requested_family.is_none_or(|family| family == NetworkAddressFamily::Ipv6);

    // GNU answers exactly what `getifaddrs` reports and `nil` when it reports
    // nothing (`network_interface_list`, src/process.c:4324-4340: a failing
    // getifaddrs returns Qnil, and the loop only walks the entries the kernel
    // gave it).  Nothing is synthesized: a host without an IPv6 address has
    // no IPv6 entry, and a sandbox with no interfaces produces an empty list.
    let mut entries = Vec::new();
    if let Some(host_entries) = sys::interface_snapshot() {
        for entry in host_entries.into_iter().rev() {
            let include = match entry.family {
                NetworkAddressFamily::Ipv4 => include_ipv4,
                NetworkAddressFamily::Ipv6 => include_ipv6,
            };
            if !include {
                continue;
            }

            if full {
                entries.push(Value::list(vec![
                    Value::string(entry.name),
                    entry.address,
                    entry.list_broadcast,
                    entry.netmask,
                ]));
            } else {
                entries.push(Value::cons(Value::string(entry.name), entry.address));
            }
        }
    }
    Ok(Value::list(entries))
}

/// (network-interface-info IFNAME) -> interface-info-or-nil
#[doc(hidden)]
pub(crate) fn builtin_network_interface_info(
    _eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_network_interface_info_impl(args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_network_interface_info_impl(args: &[Value]) -> EvalResult {
    expect_args("network-interface-info", &args, 1)?;
    let ifname_raw = args[0]
        .as_lisp_string()
        .ok_or_else(|| signal_wrong_type_string(args[0]))?;
    // GNU process.c:4499-4501 checks the whole string's SBYTES against
    // sizeof ifr_name before copying it. Count stored bytes, including NULs,
    // before decoding the name or letting the kernel interpret its first NUL.
    if ifname_raw.sbytes() >= 16 {
        return Err(signal(
            "error",
            vec![Value::string("Interface name too long")],
        ));
    }
    let ifname_raw = neovm_value::emacs_char::to_utf8_lossy(ifname_raw.as_bytes());
    let ifname = ifname_raw.split('\0').next().unwrap_or_default();

    if let Some(host_entries) = sys::interface_snapshot() {
        let mut first_match: Option<HostInterfaceEntry> = None;
        let mut ipv4_match: Option<HostInterfaceEntry> = None;

        for entry in host_entries {
            if entry.name != ifname {
                continue;
            }
            if first_match.is_none() {
                first_match = Some(entry.clone());
            }
            if entry.family == NetworkAddressFamily::Ipv4 {
                ipv4_match = Some(entry);
                break;
            }
        }

        if let Some(entry) = ipv4_match.or(first_match) {
            return Ok(Value::list(vec![
                entry.address,
                entry.info_broadcast,
                entry.netmask,
                entry.hwaddr.unwrap_or(Value::NIL),
                entry.flags,
            ]));
        }
    }

    // GNU asks the kernel about the named interface (`network_interface_info`,
    // src/process.c:4485-4505: an ioctl that fails for a name this host does
    // not have leaves `any` false and the function returns Qnil).  There is no
    // fallback record for a name the host does not report -- `"lo"` is a
    // Linux name, and on Darwin the loopback interface is `"lo0"`, so GNU
    // answers nil there.
    Ok(Value::NIL)
}

/// (network-lookup-address-info NAME &optional FAMILY HINTS) -> address-list
#[doc(hidden)]
pub(crate) fn builtin_network_lookup_address_info(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_network_lookup_address_info_impl(eval, args)
}

pub(crate) fn builtin_network_lookup_address_info_impl(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("network-lookup-address-info", &args, 1)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("network-lookup-address-info"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let name = expect_network_lookup_hostname(&args[0])?;

    let family = args.get(1).cloned().unwrap_or(Value::NIL);
    let hint_value = args.get(2).cloned().unwrap_or(Value::NIL);

    let lookup_family = if family.is_nil() {
        None
    } else {
        Some(
            NetworkAddressFamily::from_symbol_value(&family)
                .ok_or_else(|| signal("error", vec![Value::string("Unsupported family")]))?,
        )
    };
    let lookup_hint = if hint_value.is_nil() {
        None
    } else {
        Some(
            NetworkLookupHint::from_symbol_value(&hint_value)
                .ok_or_else(|| signal("error", vec![Value::string("Unsupported hints value")]))?,
        )
    };
    let entries = resolve_network_lookup_addresses(eval, &name, lookup_family, lookup_hint);
    Ok(Value::list(entries))
}

/// (signal-names) -> list-of-signal-name-strings
#[doc(hidden)]
pub(crate) fn builtin_signal_names(
    _eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_signal_names_impl(args)
}

pub(crate) fn builtin_signal_names_impl(args: &[Value]) -> EvalResult {
    expect_args("signal-names", &args, 0)?;
    Ok(Value::list(
        sys::signal_names()
            .into_iter()
            .map(Value::string)
            .collect::<Vec<_>>(),
    ))
}

/// (list-system-processes) -> process-id-list
#[doc(hidden)]
pub(crate) fn builtin_list_system_processes(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("list-system-processes", &args, 0)?;
    if let Some(default_directory) = visible_default_directory_lisp(eval) {
        let operation = Value::symbol("list-system-processes");
        let handler = super::super::fileio::find_file_name_handler_lisp_for_eval(
            eval,
            &default_directory,
            operation,
        );
        if !handler.is_nil() {
            return eval.funcall_general(handler, vec![operation]);
        }
    }
    builtin_list_system_processes_impl(args)
}

pub(crate) fn builtin_list_system_processes_impl(args: &[Value]) -> EvalResult {
    expect_args("list-system-processes", &args, 0)?;

    let mut pids = sys::list_process_ids();
    pids.sort_unstable();
    Ok(Value::list(pids.into_iter().map(Value::fixnum).collect()))
}

/// (num-processors &optional QUERY) -> integer
#[doc(hidden)]
pub(crate) fn builtin_num_processors(
    _eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_num_processors_impl(args)
}

pub(crate) fn builtin_num_processors_impl(args: &[Value]) -> EvalResult {
    if args.len() > 1 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("num-processors"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let query = args.first().and_then(NumProcessorsQuery::from_symbol_value);
    Ok(Value::fixnum(num_processors_count(query) as i64))
}

pub(super) fn num_processors_count(query: Option<NumProcessorsQuery>) -> u64 {
    match query {
        Some(NumProcessorsQuery::All) => all_processors_count(),
        Some(NumProcessorsQuery::Current) => current_processors_count(),
        None => current_processors_count_overridable(),
    }
}

#[cfg(unix)]
pub(super) fn current_processors_count_overridable() -> u64 {
    let omp_threads = std::env::var_os("OMP_NUM_THREADS");
    let omp_limit = std::env::var_os("OMP_THREAD_LIMIT");
    current_processors_count_overridable_with_env(
        omp_threads.as_deref().map(OsStrExt::as_bytes),
        omp_limit.as_deref().map(OsStrExt::as_bytes),
        current_processors_count(),
    )
}

#[cfg(not(unix))]
pub(super) fn current_processors_count_overridable() -> u64 {
    let omp_threads = std::env::var("OMP_NUM_THREADS").ok();
    let omp_limit = std::env::var("OMP_THREAD_LIMIT").ok();
    current_processors_count_overridable_with_env(
        omp_threads.as_deref().map(str::as_bytes),
        omp_limit.as_deref().map(str::as_bytes),
        current_processors_count(),
    )
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn current_processors_count_overridable_with_env(
    omp_threads: Option<&[u8]>,
    omp_limit: Option<&[u8]>,
    current_count: u64,
) -> u64 {
    let omp_threads = omp_threads.and_then(parse_openmp_threads).unwrap_or(0);
    let mut omp_limit = omp_limit.and_then(parse_openmp_threads).unwrap_or(u64::MAX);
    if omp_limit == 0 {
        omp_limit = u64::MAX;
    }

    if omp_threads != 0 {
        return omp_threads.min(omp_limit);
    }

    current_count.min(omp_limit).max(1)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn parse_openmp_threads(bytes: &[u8]) -> Option<u64> {
    let mut idx = 0;
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    if idx == bytes.len() || !bytes[idx].is_ascii_digit() {
        return None;
    }

    let start = idx;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    let value = std::str::from_utf8(&bytes[start..idx])
        .ok()?
        .parse::<u64>()
        .ok()?;

    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }

    if idx == bytes.len() || bytes[idx] == b',' {
        Some(value)
    } else {
        None
    }
}

pub(super) fn current_processors_count() -> u64 {
    std::thread::available_parallelism()
        .map(|n| n.get() as u64)
        .unwrap_or(1)
        .max(1)
}

pub(super) fn all_processors_count() -> u64 {
    let mut system = sysinfo::System::new();
    system.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
    let count = system.cpus().len() as u64;
    if count == 0 {
        current_processors_count()
    } else {
        count
    }
}

/// GNU adds a client's `:local` contact key only when `getsockname` succeeds
/// (src/process.c:3682-3689) and stores `conv_sockaddr_to_lisp`'s answer.
/// A failed query leaves the key absent, which `process-contact` reports as
/// nil -- the Darwin answer for a socket the kernel cannot name.
#[cfg(unix)]
fn client_local_contact(contact: Value, fd: std::os::fd::RawFd) -> EvalResult {
    match unix_socket_endpoint_value(fd, sys::net::SocketEnd::Local) {
        Some(local) => process_contact_plist_put(contact, ProcessKeyword::Local.value(), local),
        None => Ok(contact),
    }
}

/// (make-network-process &rest ARGS) -> process-or-nil
/// `make-network-process` with an explicit `:local` / `:remote` address
/// spec: binds or connects exactly the given inet or unix-domain address,
/// bypassing family/host/service resolution. Both arms return, so the
/// general resolution path below never runs for explicit addresses.
/// Extracted verbatim from builtin_make_network_process.
#[allow(clippy::too_many_arguments)]
pub(super) fn connect_network_process_at_explicit_address(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    explicit_address: Value,
    remote_address_value: Value,
    name: LispString,
    mut contact: Value,
    filter_val: Value,
    sentinel_val: Value,
    log_val: Value,
    resolved_coding: ProcessCodingSystems,
    buffer: Value,
    plist_val: Value,
    nowait: bool,
    server: bool,
    noquery: bool,
    stop: bool,
    server_backlog: Option<i32>,
    socket_type: NetworkSocketType,
    socket_options: Vec<NetworkSocketOptionSpec>,
    tls_parameters: Option<super::super::tls::GnutlsBootParameters>,
    tls_parameters_value: Value,
) -> EvalResult {
    let address = parse_network_address_spec(&explicit_address)?;
    match address {
        NetworkAddressSpec::Inet(addr) => {
            if socket_type == NetworkSocketType::Datagram {
                if server {
                    let socket = bind_udp_server_socket(addr, &socket_options)?;
                    let local_addr = socket.local_addr().map_err(|e| {
                        signal(
                            LispCondition::FileError,
                            vec![Value::string(format!("getsockname: {}", e))],
                        )
                    })?;
                    let zero_datagram = datagram_zero_address_for(local_addr);
                    let (datagram_socket_addr, datagram_address) = if !remote_address_value.is_nil()
                    {
                        match parse_network_address_spec(&remote_address_value)? {
                            NetworkAddressSpec::Inet(remote) => {
                                (Some(remote), socket_addr_to_lisp_value(remote))
                            }
                            #[cfg(unix)]
                            NetworkAddressSpec::Local(_) => (None, zero_datagram),
                        }
                    } else {
                        (None, zero_datagram)
                    };
                    contact = process_contact_plist_put(
                        contact,
                        ProcessKeyword::Service.value(),
                        Value::fixnum(local_addr.port() as i64),
                    )?;
                    contact = process_contact_plist_put(
                        contact,
                        ProcessKeyword::Local.value(),
                        socket_addr_to_lisp_value(local_addr),
                    )?;
                    contact = process_contact_plist_put(
                        contact,
                        ProcessKeyword::Remote.value(),
                        datagram_address,
                    )?;

                    let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                    let (processes, threads, mut buffers) =
                        eval.processes_threads_and_buffer_view_mut();
                    processes.sync_process_mark(&mut buffers, id)?;
                    if let Some(proc) = processes.get_mut(id) {
                        proc.childp = contact;
                        proc.thread = current_thread_handle(threads);
                        proc.plist = plist_val;
                        proc.status = ProcessStatusSymbol::Open.value();
                        proc.live_io_mut()
                            .set_network_socket(Some(NetworkSocket::UdpSocket(socket)));
                        proc.datagram_socket_addr = datagram_socket_addr;
                        proc.datagram_address = datagram_address;
                        if !filter_val.is_nil() {
                            proc.filter = filter_val;
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Filter.value(),
                                proc.filter,
                            )?;
                        }
                        if !sentinel_val.is_nil() {
                            proc.sentinel = sentinel_val;
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Sentinel.value(),
                                proc.sentinel,
                            )?;
                        }
                        if !log_val.is_nil() {
                            proc.log = log_val;
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Log.value(),
                                proc.log,
                            )?;
                        }
                        if !buffer.is_nil() {
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Buffer.value(),
                                buffer,
                            )?;
                        }
                        apply_connection_process_flags(proc, noquery, stop);
                    }
                    eval.processes().register_socket_fd(id).ok();
                    return Ok(Value::make_process(id));
                }

                let socket = bind_udp_client_socket(addr, &socket_options)?;
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Remote.value(),
                    socket_addr_to_lisp_value(addr),
                )?;
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Local.value(),
                    socket_addr_to_lisp_value(udp_unspecified_addr_for(addr)),
                )?;

                let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                let (processes, threads, mut buffers) =
                    eval.processes_threads_and_buffer_view_mut();
                processes.sync_process_mark(&mut buffers, id)?;
                if let Some(proc) = processes.get_mut(id) {
                    proc.live_io_mut()
                        .set_network_socket(Some(NetworkSocket::UdpSocket(socket)));
                    proc.datagram_socket_addr = Some(addr);
                    proc.datagram_address = socket_addr_to_lisp_value(addr);
                    proc.status = ProcessStatusSymbol::Open.value();
                    proc.childp = contact;
                    proc.plist = plist_val;
                    proc.thread = current_thread_handle(threads);
                    if !filter_val.is_nil() {
                        proc.filter = filter_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Filter.value(),
                            proc.filter,
                        )?;
                    }
                    if !sentinel_val.is_nil() {
                        proc.sentinel = sentinel_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Sentinel.value(),
                            proc.sentinel,
                        )?;
                    }
                    if !buffer.is_nil() {
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Buffer.value(),
                            buffer,
                        )?;
                    }
                    apply_connection_process_flags(proc, noquery, stop);
                }
                eval.processes().register_socket_fd(id).ok();
                return Ok(Value::make_process(id));
            }

            #[cfg(unix)]
            if socket_type == NetworkSocketType::Seqpacket {
                return Err(signal(
                    "error",
                    vec![Value::string("Unsupported connection type")],
                ));
            }

            if server {
                let listener =
                    bind_tcp_listener_socket(addr, server_backlog.unwrap_or(5), &socket_options)?;
                let local_addr = listener.local_addr().map_err(|e| {
                    signal(
                        LispCondition::FileError,
                        vec![Value::string(format!("getsockname: {}", e))],
                    )
                })?;
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Service.value(),
                    Value::fixnum(local_addr.port() as i64),
                )?;
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Local.value(),
                    socket_addr_to_lisp_value(local_addr),
                )?;

                let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                let (processes, threads, mut buffers) =
                    eval.processes_threads_and_buffer_view_mut();
                processes.sync_process_mark(&mut buffers, id)?;
                if let Some(proc) = processes.get_mut(id) {
                    proc.childp = contact;
                    proc.thread = current_thread_handle(threads);
                    proc.plist = plist_val;
                    proc.live_io_mut()
                        .set_network_socket(Some(NetworkSocket::TcpListener(listener)));
                    if !filter_val.is_nil() {
                        proc.filter = filter_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Filter.value(),
                            proc.filter,
                        )?;
                    }
                    if !sentinel_val.is_nil() {
                        proc.sentinel = sentinel_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Sentinel.value(),
                            proc.sentinel,
                        )?;
                    }
                    if !log_val.is_nil() {
                        proc.log = log_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Log.value(),
                            proc.log,
                        )?;
                    }
                    if !buffer.is_nil() {
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Buffer.value(),
                            buffer,
                        )?;
                    }
                    apply_connection_process_flags(proc, noquery, stop);
                }
                eval.processes().register_socket_fd(id).ok();
                return Ok(Value::make_process(id));
            }

            if nowait {
                let start = start_pending_tcp_stream_connect(vec![addr], &socket_options)?;
                let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                let (processes, threads, mut buffers) =
                    eval.processes_threads_and_buffer_view_mut();
                processes.sync_process_mark(&mut buffers, id)?;
                if let Some(proc) = processes.get_mut(id) {
                    proc.status = process_status_connect_value();
                    proc.childp = contact;
                    proc.plist = plist_val;
                    proc.thread = current_thread_handle(threads);
                    if !filter_val.is_nil() {
                        proc.filter = filter_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Filter.value(),
                            proc.filter,
                        )?;
                    }
                    if !sentinel_val.is_nil() {
                        proc.sentinel = sentinel_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Sentinel.value(),
                            proc.sentinel,
                        )?;
                    }
                    if !buffer.is_nil() {
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Buffer.value(),
                            buffer,
                        )?;
                    }
                    match start {
                        PendingNetworkConnectStart::Started(started) => {
                            let local_addr = started.stream.local_addr().ok();
                            proc.live_io_mut()
                                .set_network_socket(Some(NetworkSocket::TcpStream(started.stream)));
                            proc.set_pending_network_connect(Some(PendingNetworkConnect::Tcp {
                                remaining_addrs: started.remaining_addrs,
                                socket_options: socket_options.clone(),
                            }));
                            ProcessManager::update_tcp_client_contact(
                                proc,
                                started.remote_addr,
                                local_addr,
                            )?;
                        }
                        PendingNetworkConnectStart::Failed(code) => {
                            proc.status = process_status_failed_value(code);
                        }
                    }
                    if proc.live_io().pending_network_connect().is_some() {
                        proc.gnutls_boot_parameters = tls_parameters_value;
                    }
                    apply_connection_process_flags(proc, noquery, stop);
                }
                if eval
                    .processes()
                    .get(id)
                    .is_some_and(|proc| proc.live_io().pending_network_connect().is_some())
                {
                    eval.processes().register_socket_writable_fd(id).ok();
                }
                return Ok(Value::make_process(id));
            }

            let stream = connect_tcp_stream_socket(eval, addr, &socket_options, contact)?;
            let remote_addr = stream.peer_addr().ok();
            let local_addr = stream.local_addr().ok();

            let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
            let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
            processes.sync_process_mark(&mut buffers, id)?;
            if let Some(addr) = remote_addr {
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Remote.value(),
                    socket_addr_to_lisp_value(addr),
                )?;
            }
            if let Some(addr) = local_addr {
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Local.value(),
                    socket_addr_to_lisp_value(addr),
                )?;
            }
            if let Some(proc) = processes.get_mut(id) {
                proc.live_io_mut()
                    .set_network_socket(Some(NetworkSocket::TcpStream(stream)));
                proc.status = process_status_run_value();
                proc.childp = contact;
                proc.plist = plist_val;
                proc.thread = current_thread_handle(threads);
                if !filter_val.is_nil() {
                    proc.filter = filter_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Filter.value(),
                        proc.filter,
                    )?;
                }
                if !sentinel_val.is_nil() {
                    proc.sentinel = sentinel_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Sentinel.value(),
                        proc.sentinel,
                    )?;
                }
                if !buffer.is_nil() {
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Buffer.value(),
                        buffer,
                    )?;
                }
                apply_connection_process_flags(proc, noquery, stop);
            }
            if let Some(parameters) = tls_parameters.clone() {
                upgrade_process_to_tls::<RustlsBackend>(
                    eval,
                    id,
                    &parameters.client,
                    "make-network-process",
                    signal_gnutls_boot_error,
                )?;
            }
            eval.processes().register_socket_fd(id).ok();
            // GNU fires NO sentinel for a synchronous (non-:nowait)
            // connect: `connect_network_socket` (process.c) sets the
            // status without `exec_sentinel`; only the deferred `:nowait`
            // completion path in `wait_reading_process_output` delivers
            // "open\n" / "failed with code N\n".
            Ok(Value::make_process(id))
        }
        #[cfg(unix)]
        NetworkAddressSpec::Local(path) => {
            if socket_type == NetworkSocketType::Datagram {
                let path_value =
                    Value::heap_string(crate::emacs_core::fileio::path_to_lisp_file_name(&path));
                if server {
                    let socket = bind_unix_datagram_socket(&path, &socket_options)?;
                    let zero_datagram = datagram_zero_unix_address();
                    let (datagram_unix_path, datagram_address) = if !remote_address_value.is_nil() {
                        match parse_network_address_spec(&remote_address_value)? {
                            NetworkAddressSpec::Local(remote_path) => {
                                let remote_value = Value::heap_string(
                                    crate::emacs_core::fileio::path_to_lisp_file_name(&remote_path),
                                );
                                (Some(remote_path), remote_value)
                            }
                            NetworkAddressSpec::Inet(_) => (None, zero_datagram),
                        }
                    } else {
                        (None, zero_datagram)
                    };
                    contact = process_contact_plist_put(
                        contact,
                        ProcessKeyword::Local.value(),
                        path_value,
                    )?;
                    contact = process_contact_plist_put(
                        contact,
                        ProcessKeyword::Remote.value(),
                        datagram_address,
                    )?;

                    let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                    let (processes, threads, mut buffers) =
                        eval.processes_threads_and_buffer_view_mut();
                    processes.sync_process_mark(&mut buffers, id)?;
                    if let Some(proc) = processes.get_mut(id) {
                        proc.childp = contact;
                        proc.thread = current_thread_handle(threads);
                        proc.plist = plist_val;
                        proc.status = ProcessStatusSymbol::Open.value();
                        proc.live_io_mut()
                            .set_network_socket(Some(NetworkSocket::UnixDatagram(socket)));
                        proc.datagram_address = datagram_address;
                        proc.datagram_unix_path = datagram_unix_path;
                        if !filter_val.is_nil() {
                            proc.filter = filter_val;
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Filter.value(),
                                proc.filter,
                            )?;
                        }
                        if !sentinel_val.is_nil() {
                            proc.sentinel = sentinel_val;
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Sentinel.value(),
                                proc.sentinel,
                            )?;
                        }
                        if !log_val.is_nil() {
                            proc.log = log_val;
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Log.value(),
                                proc.log,
                            )?;
                        }
                        if !buffer.is_nil() {
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Buffer.value(),
                                buffer,
                            )?;
                        }
                        apply_connection_process_flags(proc, noquery, stop);
                    }
                    eval.processes().register_socket_fd(id).ok();
                    return Ok(Value::make_process(id));
                }

                let socket = unbound_unix_datagram_socket(&socket_options)?;
                contact =
                    process_contact_plist_put(contact, ProcessKeyword::Remote.value(), path_value)?;
                contact = client_local_contact(contact, socket.as_raw_fd())?;

                let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                let (processes, threads, mut buffers) =
                    eval.processes_threads_and_buffer_view_mut();
                processes.sync_process_mark(&mut buffers, id)?;
                if let Some(proc) = processes.get_mut(id) {
                    proc.live_io_mut()
                        .set_network_socket(Some(NetworkSocket::UnixDatagram(socket)));
                    proc.status = ProcessStatusSymbol::Open.value();
                    proc.childp = contact;
                    proc.plist = plist_val;
                    proc.thread = current_thread_handle(threads);
                    proc.datagram_address = path_value;
                    proc.datagram_unix_path = Some(path);
                    if !filter_val.is_nil() {
                        proc.filter = filter_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Filter.value(),
                            proc.filter,
                        )?;
                    }
                    if !sentinel_val.is_nil() {
                        proc.sentinel = sentinel_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Sentinel.value(),
                            proc.sentinel,
                        )?;
                    }
                    if !buffer.is_nil() {
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Buffer.value(),
                            buffer,
                        )?;
                    }
                    apply_connection_process_flags(proc, noquery, stop);
                }
                eval.processes().register_socket_fd(id).ok();
                return Ok(Value::make_process(id));
            }

            if socket_type == NetworkSocketType::Seqpacket {
                if server {
                    let listener = bind_unix_seqpacket_listener_socket(
                        &path,
                        server_backlog.unwrap_or(5),
                        &socket_options,
                        contact,
                    )?;
                    contact = process_contact_plist_put(
                        contact,
                        ProcessKeyword::Local.value(),
                        Value::heap_string(crate::emacs_core::fileio::path_to_lisp_file_name(
                            &path,
                        )),
                    )?;

                    let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                    let (processes, threads, mut buffers) =
                        eval.processes_threads_and_buffer_view_mut();
                    processes.sync_process_mark(&mut buffers, id)?;
                    if let Some(proc) = processes.get_mut(id) {
                        proc.childp = contact;
                        proc.thread = current_thread_handle(threads);
                        proc.plist = plist_val;
                        proc.live_io_mut()
                            .set_network_socket(Some(NetworkSocket::SeqpacketListener(listener)));
                        if !filter_val.is_nil() {
                            proc.filter = filter_val;
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Filter.value(),
                                proc.filter,
                            )?;
                        }
                        if !sentinel_val.is_nil() {
                            proc.sentinel = sentinel_val;
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Sentinel.value(),
                                proc.sentinel,
                            )?;
                        }
                        if !log_val.is_nil() {
                            proc.log = log_val;
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Log.value(),
                                proc.log,
                            )?;
                        }
                        if !buffer.is_nil() {
                            proc.childp = process_contact_plist_put(
                                proc.childp,
                                ProcessKeyword::Buffer.value(),
                                buffer,
                            )?;
                        }
                        apply_connection_process_flags(proc, noquery, stop);
                    }
                    eval.processes().register_socket_fd(id).ok();
                    return Ok(Value::make_process(id));
                }

                let socket = connect_unix_seqpacket_socket(eval, &path, &socket_options, contact)?;
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Remote.value(),
                    Value::heap_string(crate::emacs_core::fileio::path_to_lisp_file_name(&path)),
                )?;
                contact = client_local_contact(contact, socket.as_raw_fd())?;

                let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                let (processes, threads, mut buffers) =
                    eval.processes_threads_and_buffer_view_mut();
                processes.sync_process_mark(&mut buffers, id)?;
                if let Some(proc) = processes.get_mut(id) {
                    proc.live_io_mut()
                        .set_network_socket(Some(NetworkSocket::SeqpacketStream(socket)));
                    proc.status = process_status_run_value();
                    proc.childp = contact;
                    proc.plist = plist_val;
                    proc.thread = current_thread_handle(threads);
                    if !filter_val.is_nil() {
                        proc.filter = filter_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Filter.value(),
                            proc.filter,
                        )?;
                    }
                    if !sentinel_val.is_nil() {
                        proc.sentinel = sentinel_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Sentinel.value(),
                            proc.sentinel,
                        )?;
                    }
                    if !buffer.is_nil() {
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Buffer.value(),
                            buffer,
                        )?;
                    }
                    apply_connection_process_flags(proc, noquery, stop);
                }

                eval.processes().register_socket_fd(id).ok();

                return Ok(Value::make_process(id));
            }

            if server {
                let listener =
                    bind_unix_listener_socket(&path, server_backlog.unwrap_or(5), &socket_options)?;
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Local.value(),
                    Value::heap_string(crate::emacs_core::fileio::path_to_lisp_file_name(&path)),
                )?;

                let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                let (processes, threads, mut buffers) =
                    eval.processes_threads_and_buffer_view_mut();
                processes.sync_process_mark(&mut buffers, id)?;
                if let Some(proc) = processes.get_mut(id) {
                    proc.childp = contact;
                    proc.thread = current_thread_handle(threads);
                    proc.plist = plist_val;
                    proc.live_io_mut()
                        .set_network_socket(Some(NetworkSocket::UnixListener(listener)));
                    {
                        use std::os::unix::fs::MetadataExt;
                        let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                            network_socket_io_error("Cannot identify server socket", error)
                        })?;
                        proc.set_unix_listener_path(Some((
                            path.clone(),
                            metadata.dev(),
                            metadata.ino(),
                        )));
                    }
                    if !filter_val.is_nil() {
                        proc.filter = filter_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Filter.value(),
                            proc.filter,
                        )?;
                    }
                    if !sentinel_val.is_nil() {
                        proc.sentinel = sentinel_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Sentinel.value(),
                            proc.sentinel,
                        )?;
                    }
                    if !log_val.is_nil() {
                        proc.log = log_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Log.value(),
                            proc.log,
                        )?;
                    }
                    if !buffer.is_nil() {
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Buffer.value(),
                            buffer,
                        )?;
                    }
                    apply_connection_process_flags(proc, noquery, stop);
                }
                eval.processes().register_socket_fd(id).ok();
                return Ok(Value::make_process(id));
            }

            contact = process_contact_plist_put(
                contact,
                ProcessKeyword::Remote.value(),
                Value::heap_string(crate::emacs_core::fileio::path_to_lisp_file_name(&path)),
            )?;

            if nowait {
                let start = start_nonblocking_unix_stream_socket(&path, &socket_options)?;
                if let Ok(stream) = &start {
                    contact = client_local_contact(contact, stream.as_raw_fd())?;
                }
                let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                let (processes, threads, mut buffers) =
                    eval.processes_threads_and_buffer_view_mut();
                processes.sync_process_mark(&mut buffers, id)?;
                if let Some(proc) = processes.get_mut(id) {
                    proc.status = process_status_connect_value();
                    proc.childp = contact;
                    proc.plist = plist_val;
                    proc.thread = current_thread_handle(threads);
                    if !filter_val.is_nil() {
                        proc.filter = filter_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Filter.value(),
                            proc.filter,
                        )?;
                    }
                    if !sentinel_val.is_nil() {
                        proc.sentinel = sentinel_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Sentinel.value(),
                            proc.sentinel,
                        )?;
                    }
                    match start {
                        Ok(stream) => {
                            proc.live_io_mut()
                                .set_network_socket(Some(NetworkSocket::UnixStream(stream)));
                            proc.set_pending_network_connect(Some(PendingNetworkConnect::Local));
                        }
                        Err(err) => {
                            proc.status = process_status_failed_value(io_error_status_code(&err));
                        }
                    }
                    apply_connection_process_flags(proc, noquery, stop);
                }
                if eval
                    .processes()
                    .get(id)
                    .is_some_and(|proc| proc.live_io().pending_network_connect().is_some())
                {
                    eval.processes().register_socket_writable_fd(id).ok();
                }
                return Ok(Value::make_process(id));
            }

            let stream = connect_unix_stream_socket(eval, &path, &socket_options)?;
            contact = client_local_contact(contact, stream.as_raw_fd())?;
            let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
            let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
            processes.sync_process_mark(&mut buffers, id)?;
            if let Some(proc) = processes.get_mut(id) {
                proc.live_io_mut()
                    .set_network_socket(Some(NetworkSocket::UnixStream(stream)));
                proc.status = process_status_run_value();
                proc.childp = contact;
                proc.plist = plist_val;
                proc.thread = current_thread_handle(threads);
                if !filter_val.is_nil() {
                    proc.filter = filter_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Filter.value(),
                        proc.filter,
                    )?;
                }
                if !sentinel_val.is_nil() {
                    proc.sentinel = sentinel_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Sentinel.value(),
                        proc.sentinel,
                    )?;
                }
                if !buffer.is_nil() {
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Buffer.value(),
                        buffer,
                    )?;
                }
                apply_connection_process_flags(proc, noquery, stop);
            }

            eval.processes().register_socket_fd(id).ok();

            Ok(Value::make_process(id))
        }
    }
}

/// `make-network-process` for `:type 'datagram` (UDP): binds a server
/// socket or creates a connected client socket. Every path returns, so
/// the stream-mode server/client paths below never see datagram type.
/// Extracted verbatim from builtin_make_network_process.
#[allow(clippy::too_many_arguments)]
pub(super) fn connect_datagram_network_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    family: NetworkProcessFamily,
    host: Option<String>,
    service: Value,
    name: LispString,
    mut contact: Value,
    filter_val: Value,
    sentinel_val: Value,
    log_val: Value,
    resolved_coding: ProcessCodingSystems,
    buffer: Value,
    plist_val: Value,
    server: bool,
    noquery: bool,
    stop: bool,
    socket_options: Vec<NetworkSocketOptionSpec>,
) -> EvalResult {
    let service_str = network_service_to_addrinfo_string(&service)?;
    let host_str = host
        .clone()
        .unwrap_or_else(|| family.loopback_host().to_string());
    if server {
        let socket = bind_udp_server_socket_host(
            eval,
            host_str.as_str(),
            &service_str,
            family,
            &socket_options,
        )?;
        let local_addr = socket.local_addr().map_err(|e| {
            signal(
                LispCondition::FileError,
                vec![Value::string(format!("getsockname: {}", e))],
            )
        })?;
        let zero_datagram = datagram_zero_address_for(local_addr);
        contact = process_contact_plist_put(
            contact,
            ProcessKeyword::Service.value(),
            Value::fixnum(local_addr.port() as i64),
        )?;
        contact = process_contact_plist_put(
            contact,
            ProcessKeyword::Local.value(),
            socket_addr_to_lisp_value(local_addr),
        )?;
        contact =
            process_contact_plist_put(contact, ProcessKeyword::Remote.value(), zero_datagram)?;

        let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
        let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
        processes.sync_process_mark(&mut buffers, id)?;
        if let Some(proc) = processes.get_mut(id) {
            proc.childp = contact;
            proc.thread = current_thread_handle(threads);
            proc.plist = plist_val;
            proc.status = ProcessStatusSymbol::Open.value();
            proc.live_io_mut()
                .set_network_socket(Some(NetworkSocket::UdpSocket(socket)));
            proc.datagram_address = zero_datagram;
            proc.datagram_socket_addr = None;
            if !filter_val.is_nil() {
                proc.filter = filter_val;
                proc.childp = process_contact_plist_put(
                    proc.childp,
                    ProcessKeyword::Filter.value(),
                    proc.filter,
                )?;
            }
            if !sentinel_val.is_nil() {
                proc.sentinel = sentinel_val;
                proc.childp = process_contact_plist_put(
                    proc.childp,
                    ProcessKeyword::Sentinel.value(),
                    proc.sentinel,
                )?;
            }
            if !log_val.is_nil() {
                proc.log = log_val;
                proc.childp =
                    process_contact_plist_put(proc.childp, ProcessKeyword::Log.value(), proc.log)?;
            }
            if !buffer.is_nil() {
                proc.childp =
                    process_contact_plist_put(proc.childp, ProcessKeyword::Buffer.value(), buffer)?;
            }
            apply_connection_process_flags(proc, noquery, stop);
        }
        eval.processes().register_socket_fd(id).ok();
        return Ok(Value::make_process(id));
    }

    let (socket, remote_addr) = connect_udp_socket_host(
        eval,
        host_str.as_str(),
        &service_str,
        family,
        &socket_options,
    )?;
    contact = process_contact_plist_put(
        contact,
        ProcessKeyword::Remote.value(),
        socket_addr_to_lisp_value(remote_addr),
    )?;
    contact = process_contact_plist_put(
        contact,
        ProcessKeyword::Local.value(),
        socket_addr_to_lisp_value(udp_unspecified_addr_for(remote_addr)),
    )?;

    let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
    let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
    processes.sync_process_mark(&mut buffers, id)?;
    if let Some(proc) = processes.get_mut(id) {
        proc.live_io_mut()
            .set_network_socket(Some(NetworkSocket::UdpSocket(socket)));
        proc.datagram_socket_addr = Some(remote_addr);
        proc.datagram_address = socket_addr_to_lisp_value(remote_addr);
        proc.status = ProcessStatusSymbol::Open.value();
        proc.childp = contact;
        proc.plist = plist_val;
        proc.thread = current_thread_handle(threads);
        if !filter_val.is_nil() {
            proc.filter = filter_val;
            proc.childp = process_contact_plist_put(
                proc.childp,
                ProcessKeyword::Filter.value(),
                proc.filter,
            )?;
        }
        if !sentinel_val.is_nil() {
            proc.sentinel = sentinel_val;
            proc.childp = process_contact_plist_put(
                proc.childp,
                ProcessKeyword::Sentinel.value(),
                proc.sentinel,
            )?;
        }
        if !buffer.is_nil() {
            proc.childp =
                process_contact_plist_put(proc.childp, ProcessKeyword::Buffer.value(), buffer)?;
        }
        apply_connection_process_flags(proc, noquery, stop);
    }
    eval.processes().register_socket_fd(id).ok();
    Ok(Value::make_process(id))
}

/// `make-network-process` server mode for stream sockets: bind, listen,
/// and register the accepting process. Always returns. Extracted
/// verbatim from builtin_make_network_process.
#[allow(clippy::too_many_arguments)]
pub(super) fn listen_stream_network_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    family: NetworkProcessFamily,
    host: Option<String>,
    service: Value,
    name: LispString,
    mut contact: Value,
    filter_val: Value,
    sentinel_val: Value,
    log_val: Value,
    resolved_coding: ProcessCodingSystems,
    buffer: Value,
    plist_val: Value,
    noquery: bool,
    stop: bool,
    server_backlog: Option<i32>,
    socket_options: Vec<NetworkSocketOptionSpec>,
) -> EvalResult {
    let service_str = network_service_to_addrinfo_string(&service)?;
    let host_str = host
        .clone()
        .unwrap_or_else(|| family.loopback_host().to_string());
    let listener = bind_tcp_listener_host(
        eval,
        host_str.as_str(),
        &service_str,
        family,
        server_backlog.unwrap_or(5),
        &socket_options,
    )?;
    let local_addr = listener.local_addr().map_err(|e| {
        signal(
            LispCondition::FileError,
            vec![Value::string(format!("getsockname: {}", e))],
        )
    })?;
    let local = socket_addr_to_lisp_value(local_addr);
    let actual_service = Value::fixnum(local_addr.port() as i64);
    contact = process_contact_plist_put(contact, ProcessKeyword::Service.value(), actual_service)?;
    contact = process_contact_plist_put(contact, ProcessKeyword::Local.value(), local)?;

    let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
    let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
    processes.sync_process_mark(&mut buffers, id)?;
    if let Some(proc) = processes.get_mut(id) {
        proc.childp = contact;
        proc.thread = current_thread_handle(threads);
        proc.plist = plist_val;
        proc.live_io_mut()
            .set_network_socket(Some(NetworkSocket::TcpListener(listener)));
        if !filter_val.is_nil() {
            proc.filter = filter_val;
            proc.childp = process_contact_plist_put(
                proc.childp,
                ProcessKeyword::Filter.value(),
                proc.filter,
            )?;
        }
        if !sentinel_val.is_nil() {
            proc.sentinel = sentinel_val;
            proc.childp = process_contact_plist_put(
                proc.childp,
                ProcessKeyword::Sentinel.value(),
                proc.sentinel,
            )?;
        }
        if !log_val.is_nil() {
            proc.log = log_val;
            proc.childp =
                process_contact_plist_put(proc.childp, ProcessKeyword::Log.value(), proc.log)?;
        }
        if !buffer.is_nil() {
            proc.childp =
                process_contact_plist_put(proc.childp, ProcessKeyword::Buffer.value(), buffer)?;
        }
        apply_connection_process_flags(proc, noquery, stop);
    }
    eval.processes().register_socket_fd(id).ok();
    Ok(Value::make_process(id))
}

/// `sizeof(sockaddr_un.sun_path)`. Linux is 108; Darwin is 104. Derived from
/// the libc struct so the two platforms cannot drift.
#[cfg(unix)]
fn unix_sun_path_capacity() -> usize {
    std::mem::size_of::<libc::sockaddr_un>() - std::mem::offset_of!(libc::sockaddr_un, sun_path)
}

/// `make-network-process` for `:family 'local` (unix-domain sockets):
/// server bind/listen or client connect on a filesystem socket path,
/// stream or datagram. Diverges on every path (non-unix builds signal),
/// so the inet resolution below never runs for local family. Extracted
/// verbatim from builtin_make_network_process.
#[allow(clippy::too_many_arguments)]
#[allow(unused_variables)] // family/host_value feed cfg(unix)-gated arms
pub(super) fn connect_local_socket_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    family: NetworkProcessFamily,
    host_value: Value,
    service: Value,
    name: LispString,
    mut contact: Value,
    filter_val: Value,
    sentinel_val: Value,
    log_val: Value,
    resolved_coding: ProcessCodingSystems,
    buffer: Value,
    plist_val: Value,
    nowait: bool,
    server: bool,
    noquery: bool,
    stop: bool,
    server_backlog: Option<i32>,
    socket_type: NetworkSocketType,
    socket_options: Vec<NetworkSocketOptionSpec>,
    tls_parameters: Option<super::super::tls::GnutlsBootParameters>,
    remote_address_value: Value,
) -> EvalResult {
    #[cfg(not(unix))]
    {
        return Err(signal(
            "error",
            vec![Value::string("Unknown address family")],
        ));
    }

    #[cfg(unix)]
    {
        let service_string = neovm_eval::emacs_core::builtins::expect_lisp_string(&service)?;
        // GNU src/process.c:4115-4116 (Emacs 31.1, a360712c): family local
        // rejects a service whose byte length is >= sizeof(sun_path) before
        // any socket call. Equality with the array size is an error. SBYTES,
        // not the character length. Covers bind and connect.
        if unix_sun_path_capacity() <= service_string.byte_len() {
            return Err(signal(
                "error",
                vec![Value::string("Service name too long")],
            ));
        }
        let service_path =
            crate::emacs_core::fileio::EncodedOsPath::from_gnu_raw_ssdata(service_string);
        if !host_value.is_nil() {
            contact = process_contact_plist_put(contact, ProcessKeyword::Host.value(), Value::NIL)?;
        }

        if socket_type == NetworkSocketType::Datagram {
            let service_path_value = Value::heap_string(
                crate::emacs_core::fileio::path_to_lisp_file_name(&service_path),
            );
            if server {
                let socket = bind_unix_datagram_socket(&service_path, &socket_options)?;
                let zero_datagram = datagram_zero_unix_address();
                let (datagram_unix_path, datagram_address) = if !remote_address_value.is_nil() {
                    match parse_network_address_spec(&remote_address_value)? {
                        NetworkAddressSpec::Local(remote_path) => {
                            let remote_value = Value::heap_string(
                                crate::emacs_core::fileio::path_to_lisp_file_name(&remote_path),
                            );
                            (Some(remote_path), remote_value)
                        }
                        NetworkAddressSpec::Inet(_) => (None, zero_datagram),
                    }
                } else {
                    (None, zero_datagram)
                };
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Local.value(),
                    service_path_value,
                )?;
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Remote.value(),
                    datagram_address,
                )?;

                let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                let (processes, threads, mut buffers) =
                    eval.processes_threads_and_buffer_view_mut();
                processes.sync_process_mark(&mut buffers, id)?;
                if let Some(proc) = processes.get_mut(id) {
                    proc.childp = contact;
                    proc.thread = current_thread_handle(threads);
                    proc.plist = plist_val;
                    proc.status = ProcessStatusSymbol::Open.value();
                    proc.live_io_mut()
                        .set_network_socket(Some(NetworkSocket::UnixDatagram(socket)));
                    proc.datagram_address = datagram_address;
                    proc.datagram_unix_path = datagram_unix_path;
                    if !filter_val.is_nil() {
                        proc.filter = filter_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Filter.value(),
                            proc.filter,
                        )?;
                    }
                    if !sentinel_val.is_nil() {
                        proc.sentinel = sentinel_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Sentinel.value(),
                            proc.sentinel,
                        )?;
                    }
                    if !log_val.is_nil() {
                        proc.log = log_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Log.value(),
                            proc.log,
                        )?;
                    }
                    if !buffer.is_nil() {
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Buffer.value(),
                            buffer,
                        )?;
                    }
                    apply_connection_process_flags(proc, noquery, stop);
                }
                eval.processes().register_socket_fd(id).ok();
                return Ok(Value::make_process(id));
            }

            let socket = unbound_unix_datagram_socket(&socket_options)?;
            contact = process_contact_plist_put(
                contact,
                ProcessKeyword::Remote.value(),
                service_path_value,
            )?;
            contact = client_local_contact(contact, socket.as_raw_fd())?;

            let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
            let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
            processes.sync_process_mark(&mut buffers, id)?;
            if let Some(proc) = processes.get_mut(id) {
                proc.live_io_mut()
                    .set_network_socket(Some(NetworkSocket::UnixDatagram(socket)));
                proc.status = ProcessStatusSymbol::Open.value();
                proc.childp = contact;
                proc.plist = plist_val;
                proc.thread = current_thread_handle(threads);
                proc.datagram_address = service_path_value;
                proc.datagram_unix_path = Some(service_path.into_path_buf());
                if !filter_val.is_nil() {
                    proc.filter = filter_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Filter.value(),
                        proc.filter,
                    )?;
                }
                if !sentinel_val.is_nil() {
                    proc.sentinel = sentinel_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Sentinel.value(),
                        proc.sentinel,
                    )?;
                }
                if !buffer.is_nil() {
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Buffer.value(),
                        buffer,
                    )?;
                }
                apply_connection_process_flags(proc, noquery, stop);
            }

            eval.processes().register_socket_fd(id).ok();
            return Ok(Value::make_process(id));
        }

        if socket_type == NetworkSocketType::Seqpacket {
            if server {
                let listener = bind_unix_seqpacket_listener_socket(
                    &service_path,
                    server_backlog.unwrap_or(5),
                    &socket_options,
                    contact,
                )?;
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Local.value(),
                    Value::heap_string(crate::emacs_core::fileio::path_to_lisp_file_name(
                        &service_path,
                    )),
                )?;

                let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
                let (processes, threads, mut buffers) =
                    eval.processes_threads_and_buffer_view_mut();
                processes.sync_process_mark(&mut buffers, id)?;
                if let Some(proc) = processes.get_mut(id) {
                    proc.childp = contact;
                    proc.thread = current_thread_handle(threads);
                    proc.plist = plist_val;
                    proc.live_io_mut()
                        .set_network_socket(Some(NetworkSocket::SeqpacketListener(listener)));
                    if !filter_val.is_nil() {
                        proc.filter = filter_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Filter.value(),
                            proc.filter,
                        )?;
                    }
                    if !sentinel_val.is_nil() {
                        proc.sentinel = sentinel_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Sentinel.value(),
                            proc.sentinel,
                        )?;
                    }
                    if !log_val.is_nil() {
                        proc.log = log_val;
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Log.value(),
                            proc.log,
                        )?;
                    }
                    if !buffer.is_nil() {
                        proc.childp = process_contact_plist_put(
                            proc.childp,
                            ProcessKeyword::Buffer.value(),
                            buffer,
                        )?;
                    }
                    apply_connection_process_flags(proc, noquery, stop);
                }
                eval.processes().register_socket_fd(id).ok();
                return Ok(Value::make_process(id));
            }

            let socket =
                connect_unix_seqpacket_socket(eval, &service_path, &socket_options, contact)?;
            contact = process_contact_plist_put(
                contact,
                ProcessKeyword::Remote.value(),
                Value::heap_string(crate::emacs_core::fileio::path_to_lisp_file_name(
                    &service_path,
                )),
            )?;
            contact = client_local_contact(contact, socket.as_raw_fd())?;

            let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
            let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
            processes.sync_process_mark(&mut buffers, id)?;
            if let Some(proc) = processes.get_mut(id) {
                proc.live_io_mut()
                    .set_network_socket(Some(NetworkSocket::SeqpacketStream(socket)));
                proc.status = process_status_run_value();
                proc.childp = contact;
                proc.plist = plist_val;
                proc.thread = current_thread_handle(threads);
                if !filter_val.is_nil() {
                    proc.filter = filter_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Filter.value(),
                        proc.filter,
                    )?;
                }
                if !sentinel_val.is_nil() {
                    proc.sentinel = sentinel_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Sentinel.value(),
                        proc.sentinel,
                    )?;
                }
                if !buffer.is_nil() {
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Buffer.value(),
                        buffer,
                    )?;
                }
                apply_connection_process_flags(proc, noquery, stop);
            }

            eval.processes().register_socket_fd(id).ok();

            return Ok(Value::make_process(id));
        }

        if server {
            let listener = bind_unix_listener_socket(
                &service_path,
                server_backlog.unwrap_or(5),
                &socket_options,
            )?;
            contact = process_contact_plist_put(
                contact,
                ProcessKeyword::Local.value(),
                Value::heap_string(crate::emacs_core::fileio::path_to_lisp_file_name(
                    &service_path,
                )),
            )?;

            let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
            let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
            processes.sync_process_mark(&mut buffers, id)?;
            if let Some(proc) = processes.get_mut(id) {
                proc.childp = contact;
                proc.thread = current_thread_handle(threads);
                proc.plist = plist_val;
                proc.live_io_mut()
                    .set_network_socket(Some(NetworkSocket::UnixListener(listener)));
                {
                    use std::os::unix::fs::MetadataExt;
                    let metadata = std::fs::symlink_metadata(&service_path).map_err(|error| {
                        network_socket_io_error("Cannot identify server socket", error)
                    })?;
                    proc.set_unix_listener_path(Some((
                        service_path.to_path_buf(),
                        metadata.dev(),
                        metadata.ino(),
                    )));
                }
                if !filter_val.is_nil() {
                    proc.filter = filter_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Filter.value(),
                        proc.filter,
                    )?;
                }
                if !sentinel_val.is_nil() {
                    proc.sentinel = sentinel_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Sentinel.value(),
                        proc.sentinel,
                    )?;
                }
                if !log_val.is_nil() {
                    proc.log = log_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Log.value(),
                        proc.log,
                    )?;
                }
                if !buffer.is_nil() {
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Buffer.value(),
                        buffer,
                    )?;
                }
                apply_connection_process_flags(proc, noquery, stop);
            }
            if let Some(parameters) = tls_parameters.clone() {
                upgrade_process_to_tls::<RustlsBackend>(
                    eval,
                    id,
                    &parameters.client,
                    "make-network-process",
                    signal_gnutls_boot_error,
                )?;
            }
            eval.processes().register_socket_fd(id).ok();
            return Ok(Value::make_process(id));
        }

        contact = process_contact_plist_put(
            contact,
            ProcessKeyword::Remote.value(),
            Value::heap_string(crate::emacs_core::fileio::path_to_lisp_file_name(
                &service_path,
            )),
        )?;

        if nowait {
            let start = start_nonblocking_unix_stream_socket(&service_path, &socket_options)?;
            if let Ok(stream) = &start {
                contact = client_local_contact(contact, stream.as_raw_fd())?;
            }
            let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
            let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
            processes.sync_process_mark(&mut buffers, id)?;
            if let Some(proc) = processes.get_mut(id) {
                proc.status = process_status_connect_value();
                proc.childp = contact;
                proc.plist = plist_val;
                proc.thread = current_thread_handle(threads);
                if !filter_val.is_nil() {
                    proc.filter = filter_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Filter.value(),
                        proc.filter,
                    )?;
                }
                if !sentinel_val.is_nil() {
                    proc.sentinel = sentinel_val;
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Sentinel.value(),
                        proc.sentinel,
                    )?;
                }
                if !buffer.is_nil() {
                    proc.childp = process_contact_plist_put(
                        proc.childp,
                        ProcessKeyword::Buffer.value(),
                        buffer,
                    )?;
                }
                match start {
                    Ok(stream) => {
                        proc.live_io_mut()
                            .set_network_socket(Some(NetworkSocket::UnixStream(stream)));
                        proc.set_pending_network_connect(Some(PendingNetworkConnect::Local));
                    }
                    Err(err) => {
                        proc.status = process_status_failed_value(io_error_status_code(&err));
                    }
                }
                apply_connection_process_flags(proc, noquery, stop);
            }
            if eval
                .processes()
                .get(id)
                .is_some_and(|proc| proc.live_io().pending_network_connect().is_some())
            {
                eval.processes().register_socket_writable_fd(id).ok();
            }
            return Ok(Value::make_process(id));
        }

        let stream = connect_unix_stream_socket(eval, &service_path, &socket_options)?;
        contact = client_local_contact(contact, stream.as_raw_fd())?;
        let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
        let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
        processes.sync_process_mark(&mut buffers, id)?;
        if let Some(proc) = processes.get_mut(id) {
            proc.live_io_mut()
                .set_network_socket(Some(NetworkSocket::UnixStream(stream)));
            proc.status = process_status_run_value();
            proc.childp = contact;
            proc.plist = plist_val;
            proc.thread = current_thread_handle(threads);
            if !filter_val.is_nil() {
                proc.filter = filter_val;
                proc.childp = process_contact_plist_put(
                    proc.childp,
                    ProcessKeyword::Filter.value(),
                    proc.filter,
                )?;
            }
            if !sentinel_val.is_nil() {
                proc.sentinel = sentinel_val;
                proc.childp = process_contact_plist_put(
                    proc.childp,
                    ProcessKeyword::Sentinel.value(),
                    proc.sentinel,
                )?;
            }
            if !buffer.is_nil() {
                proc.childp =
                    process_contact_plist_put(proc.childp, ProcessKeyword::Buffer.value(), buffer)?;
            }
            apply_connection_process_flags(proc, noquery, stop);
        }

        eval.processes().register_socket_fd(id).ok();

        Ok(Value::make_process(id))
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_make_network_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if args.is_empty() {
        return Ok(Value::NIL);
    }
    check_keyword_arg_pairs(&args)?;
    // GNU resolves :type before validating :name (process.c:4001-4016).
    // Use the first occurrence, as plist_get does for the saved contact list.
    let socket_type =
        parse_network_socket_type(&make_process_keyword_arg(&args, ProcessKeyword::Type))?;
    eval.sync_process_read_config_from_visible_variables();

    // ---- Parse all keyword arguments ----
    let mut name: Option<LispString> = None;
    let mut host_value = Value::NIL;
    let mut service: Option<Value> = None;
    let mut server = false;
    let mut server_value = Value::NIL;
    let mut family_value = Value::NIL;
    let mut local_address_value = Value::NIL;
    let mut remote_address_value = Value::NIL;
    let mut nowait = false;
    let mut contact = Value::list(args.to_vec());
    let mut filter_val = Value::NIL;
    let mut sentinel_val = Value::NIL;
    let mut log_val = Value::NIL;
    let mut buffer_val = Value::NIL;
    let mut coding_val = Value::NIL;
    let mut tls_parameters_val = Value::NIL;
    let mut noquery = false;
    let mut plist_val = Value::NIL;
    let mut stop_val = Value::NIL;
    let socket_options = collect_network_socket_options(&args);

    let mut seen_keywords = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let key = &args[i];
        let value = args.get(i + 1).cloned().unwrap_or(Value::NIL);
        let Some(keyword) = ProcessKeyword::from_value(key) else {
            i += 2;
            continue;
        };
        if process_keyword_already_seen(&mut seen_keywords, keyword) {
            i += 2;
            continue;
        }
        match keyword {
            ProcessKeyword::Name => name = Some(expect_process_name_lisp_string(&value)?),
            ProcessKeyword::Host => host_value = value,
            ProcessKeyword::Service => service = Some(value),
            ProcessKeyword::Server => {
                server = value.is_truthy();
                server_value = value;
            }
            ProcessKeyword::Family => family_value = value,
            ProcessKeyword::Nowait => nowait = value.is_truthy(),
            ProcessKeyword::Filter => filter_val = value,
            ProcessKeyword::Sentinel => sentinel_val = value,
            ProcessKeyword::Log => log_val = value,
            ProcessKeyword::Buffer => buffer_val = value,
            ProcessKeyword::Coding => coding_val = value,
            ProcessKeyword::TlsParameters => tls_parameters_val = value,
            ProcessKeyword::Noquery => noquery = value.is_truthy(),
            ProcessKeyword::Stop => stop_val = value,
            ProcessKeyword::Local => local_address_value = value,
            ProcessKeyword::Remote => remote_address_value = value,
            ProcessKeyword::Plist => plist_val = value,
            _ => {}
        }
        i += 2;
    }

    let Some(name) = name else {
        return Err(signal(
            "error",
            vec![Value::string("Missing :name keyword parameter")],
        ));
    };

    if server && nowait {
        return Err(signal(
            "error",
            vec![Value::string("`:server' is incompatible with `:nowait'")],
        ));
    }
    let plist_val = copy_process_plist(plist_val)?;
    let stop = stop_val.is_truthy();
    let server_backlog = if server {
        Some(network_server_backlog(server_value)?)
    } else {
        None
    };
    // Keep newly allocated `contact` and `plist_val` (along with the caller's
    // arguments and process name properties) rooted across `ENCODE_FILE` hooks
    // in `parse_make_network_tls_parameters` and subsequent buffer creation
    // until the new process owns them.
    let mut network_roots =
        neovm_eval::emacs_core::eval::data::file_coding::FileCodingRoots::enter(eval);
    network_roots.root_slice(args);
    network_roots.root_value(contact);
    network_roots.root_value(plist_val);
    network_roots.root_string_properties(&name);
    let eval = network_roots.context();
    let tls_parameters = parse_make_network_tls_parameters(eval, tls_parameters_val)?;

    // Resolve :buffer to a buffer name (creating buffer if needed).
    let buffer = if !buffer_val.is_nil() {
        parse_make_process_buffer(eval, &buffer_val)?
    } else {
        Value::NIL
    };

    // Capture the dynamic coding environment once and pass it through every
    // connection strategy.  GNU's `set_network_socket_coding_system` gives
    // `coding-system-for-read/write` precedence over the operation/default
    // codings; URL binds the read side to `binary` around this call.
    let multibyte = ProcessBufferMultibyteness {
        process_buffer: match resolve_buffer_for_process_lookup_in_state(
            &eval.edit.buffers,
            &buffer,
        ) {
            Ok(Some(bid)) => eval
                .edit
                .buffers
                .get(bid)
                .map(|b| b.get_multibyte())
                .unwrap_or(true),
            // No buffer (or unresolved) -> `buffer_defaults` is multibyte.
            _ => true,
        },
        current_buffer: eval
            .edit
            .buffers
            .current_buffer()
            .map(|buffer| buffer.get_multibyte())
            .unwrap_or(true),
    };
    let mut coding_environment = NetworkProcessCodingEnvironment {
        coding_system_for_read: eval.visible_variable_value_or_nil("coding-system-for-read"),
        coding_system_for_write: eval.visible_variable_value_or_nil("coding-system-for-write"),
        operation_coding_system: Value::NIL,
        default_process_coding_system: eval
            .visible_variable_value_or_nil("default-process-coding-system"),
        short_circuit: ConnectionProcessUnibyteShortCircuit::network(multibyte),
    };

    let explicit_address = if server {
        local_address_value
    } else {
        remote_address_value
    };
    if !explicit_address.is_nil() {
        // A `:local`/`:remote` address carries no HOST and SERVICE, so GNU's
        // `NILP (host) || NILP (service)` guard leaves `coding_systems` nil and
        // the alist is never reached (src/process.c:3325-3330).
        let resolved_coding =
            resolve_network_process_coding_systems(coding_val, coding_environment);
        return connect_network_process_at_explicit_address(
            eval,
            explicit_address,
            remote_address_value,
            name,
            contact,
            filter_val,
            sentinel_val,
            log_val,
            resolved_coding,
            buffer,
            plist_val,
            nowait,
            server,
            noquery,
            stop,
            server_backlog,
            socket_type,
            socket_options,
            tls_parameters,
            tls_parameters_val,
        );
    }

    let family = parse_network_process_family(&family_value)?;
    let host = parse_network_host(&host_value, family)?;

    let service = service.unwrap_or(Value::NIL);
    if service.is_nil() {
        return Err(signal_wrong_type_string(Value::NIL));
    }
    if coding_val.is_nil() {
        coding_environment.operation_coding_system =
            find_network_operation_coding_system(eval, &name, buffer, host_value, service)?;
    }
    let resolved_coding = resolve_network_process_coding_systems(coding_val, coding_environment);

    if family.is_local() {
        return connect_local_socket_process(
            eval,
            family,
            host_value,
            service,
            name,
            contact,
            filter_val,
            sentinel_val,
            log_val,
            resolved_coding,
            buffer,
            plist_val,
            nowait,
            server,
            noquery,
            stop,
            server_backlog,
            socket_type,
            socket_options,
            tls_parameters,
            remote_address_value,
        );
    }

    if socket_type == NetworkSocketType::Datagram {
        return connect_datagram_network_process(
            eval,
            family,
            host,
            service,
            name,
            contact,
            filter_val,
            sentinel_val,
            log_val,
            resolved_coding,
            buffer,
            plist_val,
            server,
            noquery,
            stop,
            socket_options,
        );
    }

    #[cfg(unix)]
    if socket_type == NetworkSocketType::Seqpacket {
        return Err(signal(
            "error",
            vec![Value::string("Unsupported connection type")],
        ));
    }

    if server {
        return listen_stream_network_process(
            eval,
            family,
            host,
            service,
            name,
            contact,
            filter_val,
            sentinel_val,
            log_val,
            resolved_coding,
            buffer,
            plist_val,
            noquery,
            stop,
            server_backlog,
            socket_options,
        );
    }

    // ---- Client mode: establish TCP connection ----
    let host_str = host.unwrap_or_else(|| family.loopback_host().to_string());
    let service_str = network_service_to_addrinfo_string(&service)?;

    if nowait {
        let immediate_start =
            nowait_tcp_immediate_addrs(host_value, &host_str, &service_str, family)
                .map(|addrs| start_pending_tcp_stream_connect(addrs, &socket_options))
                .transpose()?;
        let (immediate_start, pending_dns) = if immediate_start.is_some() {
            (immediate_start, None)
        } else if crate::emacs_core::platform_facts::ASYNC_GETADDRINFO {
            (
                None,
                Some(start_async_network_dns_lookup(
                    host_str.clone(),
                    service_str.clone(),
                    family,
                    NetworkSocketType::Stream,
                    socket_options.clone(),
                    eval.processes().wait_notifier(),
                )),
            )
        } else {
            // GNU without `getaddrinfo_a` resolves even a `:nowait` client
            // synchronously and signals a lookup failure before the process
            // exists (src/process.c:4203-4205); a successful lookup still
            // starts the non-blocking connect below.
            let addrs = resolve_network_socket_addrs(
                eval,
                &host_str,
                &service_str,
                family,
                NetworkSocketType::Stream,
            )?;
            (
                Some(start_pending_tcp_stream_connect(addrs, &socket_options)?),
                None,
            )
        };

        let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
        let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
        processes.sync_process_mark(&mut buffers, id)?;
        if let Some(proc) = processes.get_mut(id) {
            proc.status = process_status_connect_value();
            proc.childp = contact;
            proc.plist = plist_val;
            proc.thread = current_thread_handle(threads);
            if !filter_val.is_nil() {
                proc.filter = filter_val;
                proc.childp = process_contact_plist_put(
                    proc.childp,
                    ProcessKeyword::Filter.value(),
                    proc.filter,
                )?;
            }
            if !sentinel_val.is_nil() {
                proc.sentinel = sentinel_val;
                proc.childp = process_contact_plist_put(
                    proc.childp,
                    ProcessKeyword::Sentinel.value(),
                    proc.sentinel,
                )?;
            }
            if !buffer.is_nil() {
                proc.childp =
                    process_contact_plist_put(proc.childp, ProcessKeyword::Buffer.value(), buffer)?;
            }
            if let Some(start) = immediate_start {
                match start {
                    PendingNetworkConnectStart::Started(started) => {
                        let local_addr = started.stream.local_addr().ok();
                        proc.live_io_mut()
                            .set_network_socket(Some(NetworkSocket::TcpStream(started.stream)));
                        proc.set_pending_network_connect(Some(PendingNetworkConnect::Tcp {
                            remaining_addrs: started.remaining_addrs,
                            socket_options: socket_options.clone(),
                        }));
                        ProcessManager::update_tcp_client_contact(
                            proc,
                            started.remote_addr,
                            local_addr,
                        )?;
                    }
                    PendingNetworkConnectStart::Failed(code) => {
                        proc.status = process_status_failed_value(code);
                    }
                }
            } else if let Some(pending_dns) = pending_dns {
                proc.set_pending_network_connect(Some(PendingNetworkConnect::Dns(pending_dns)));
            }
            if proc.live_io().pending_network_connect().is_some() {
                proc.gnutls_boot_parameters = tls_parameters_val;
            }
            apply_connection_process_flags(proc, noquery, stop);
        }
        if eval.processes().get(id).is_some_and(|proc| {
            proc.live_io().network_socket().is_some()
                && proc.live_io().pending_network_connect().is_some()
        }) {
            eval.processes().register_socket_writable_fd(id).ok();
        }
        return Ok(Value::make_process(id));
    }

    let stream = connect_tcp_stream_host(
        eval,
        host_str.as_str(),
        &service_str,
        family,
        &socket_options,
        contact,
    )?;
    let remote_addr = stream.peer_addr().ok();
    let local_addr = stream.local_addr().ok();

    let id = create_network_process_record(eval, name, buffer, resolved_coding)?;
    let (processes, threads, mut buffers) = eval.processes_threads_and_buffer_view_mut();
    processes.sync_process_mark(&mut buffers, id)?;
    if let Some(addr) = remote_addr {
        contact = process_contact_plist_put(
            contact,
            ProcessKeyword::Remote.value(),
            socket_addr_to_lisp_value(addr),
        )?;
    }
    if let Some(addr) = local_addr {
        contact = process_contact_plist_put(
            contact,
            ProcessKeyword::Local.value(),
            socket_addr_to_lisp_value(addr),
        )?;
    }
    if let Some(proc) = processes.get_mut(id) {
        proc.live_io_mut()
            .set_network_socket(Some(NetworkSocket::TcpStream(stream)));
        proc.status = process_status_run_value();
        proc.childp = contact;
        proc.plist = plist_val;
        proc.thread = current_thread_handle(threads);
        if !filter_val.is_nil() {
            proc.filter = filter_val;
            proc.childp = process_contact_plist_put(
                proc.childp,
                ProcessKeyword::Filter.value(),
                proc.filter,
            )?;
        }
        if !sentinel_val.is_nil() {
            proc.sentinel = sentinel_val;
            proc.childp = process_contact_plist_put(
                proc.childp,
                ProcessKeyword::Sentinel.value(),
                proc.sentinel,
            )?;
        }
        if !buffer.is_nil() {
            proc.childp =
                process_contact_plist_put(proc.childp, ProcessKeyword::Buffer.value(), buffer)?;
        }
        apply_connection_process_flags(proc, noquery, stop);
    }

    if let Some(parameters) = tls_parameters {
        upgrade_process_to_tls::<RustlsBackend>(
            eval,
            id,
            &parameters.client,
            "make-network-process",
            signal_gnutls_boot_error,
        )?;
    }

    eval.processes().register_socket_fd(id).ok();

    // GNU fires NO sentinel for a synchronous (non-:nowait) connect -- see the
    // TCP branch above.
    Ok(Value::make_process(id))
}

/// Install the output descriptor before a newly created process is exposed.
fn initialize_created_process_output(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    result: EvalResult,
) -> EvalResult {
    let value = result?;
    if let Some(id) = value.as_process_id() {
        eval.setup_process_output_descriptor(id)?;
        // :stderr BUFFER constructs a separate pipe through the manager seam.
        // An existing :stderr PROCESS already owns a descriptor and is reused.
        let stderr = eval
            .processes()
            .get_any(id)
            .and_then(|proc| proc.stderrproc.as_process_id());
        if let Some(stderr) = stderr
            && eval
                .processes()
                .get_any(stderr)
                .is_some_and(|proc| proc.encoding_state.coding().is_none())
        {
            eval.setup_process_output_descriptor(stderr)?;
        }
    }
    Ok(value)
}

/// (make-pipe-process &rest ARGS) -> process-or-nil
#[doc(hidden)]
pub(crate) fn builtin_make_pipe_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    eval.sync_process_read_config_from_visible_variables();
    let coding_variables = read_connection_process_coding_variables(eval);
    let (processes, threads, mut buffers, coding_systems) =
        eval.processes_threads_buffer_view_and_coding_systems_mut();
    let result = builtin_make_pipe_process_impl(
        processes,
        &mut buffers,
        threads,
        Some(coding_systems),
        coding_variables,
        args,
        symbol_mode,
    );
    initialize_created_process_output(eval, result)
}

/// Capture the dynamic coding variables the way GNU reads them: at the moment
/// the primitive runs, in the buffer that is current then.
pub(super) fn read_connection_process_coding_variables(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> ConnectionProcessCodingVariables {
    ConnectionProcessCodingVariables {
        coding_system_for_read: eval.visible_variable_value_or_nil("coding-system-for-read"),
        coding_system_for_write: eval.visible_variable_value_or_nil("coding-system-for-write"),
        default_process_coding_system: eval
            .visible_variable_value_or_nil("default-process-coding-system"),
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_make_pipe_process_impl(
    processes: &mut ProcessManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    threads: &ThreadManager,
    coding_systems: Option<&neovm_text::emacs_core::coding::CodingSystemManager>,
    coding_variables: ConnectionProcessCodingVariables,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    if args.is_empty() {
        return Ok(Value::NIL);
    }
    check_keyword_arg_pairs(&args)?;

    let contact = Value::list(args.to_vec());
    let mut name: Option<LispString> = None;
    let mut buffer: Option<Value> = None;
    let mut filter = Value::NIL;
    let mut sentinel = Value::NIL;
    let mut coding = Value::NIL;
    let mut coding_present = false;
    let mut noquery = false;
    let mut stop = false;
    let mut plist = Value::NIL;

    let mut seen_keywords = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let key = &args[i];
        let value = args.get(i + 1).cloned().unwrap_or(Value::NIL);
        let Some(keyword) = ProcessKeyword::from_value(key) else {
            i += 2;
            continue;
        };
        if process_keyword_already_seen(&mut seen_keywords, keyword) {
            i += 2;
            continue;
        }
        match keyword {
            ProcessKeyword::Name => {
                name = Some(expect_process_name_lisp_string(&value)?);
            }
            ProcessKeyword::Buffer => {
                buffer = Some(parse_make_process_buffer_in_state(buffers, &value)?);
            }
            ProcessKeyword::Filter => filter = value,
            ProcessKeyword::Sentinel => sentinel = value,
            ProcessKeyword::Coding => {
                coding = value;
                coding_present = true;
            }
            ProcessKeyword::Noquery => noquery = value.is_truthy(),
            ProcessKeyword::Stop => stop = value.is_truthy(),
            ProcessKeyword::Plist => plist = value,
            _ => {}
        }
        i += 2;
    }

    let Some(name) = name else {
        return Err(signal(
            "error",
            vec![Value::string("Missing :name keyword parameter")],
        ));
    };

    let resolved_buffer = match buffer {
        Some(explicit) => explicit,
        None => {
            // Issue #131: buffer-name lookup/creation takes a `&str`; a lossy
            // UTF-8 rendering is the right display form here and avoids the
            // buggy storage-string sentinels.
            let name_runtime = neovm_value::emacs_char::to_utf8_lossy(name.as_bytes());
            let id = buffers
                .find_buffer_by_name(&name_runtime)
                .unwrap_or_else(|| buffers.create_buffer(&name_runtime));
            Value::make_buffer(id)
        }
    };
    // GNU runs `Fmake_pipe_process`'s own chain here (src/process.c:2517-2570)
    // and then validates the RESULT, not the `:coding` keyword, by handing it
    // to `setup_process_coding_systems` -> `setup_coding_system`
    // ("This may signal an error", :2573).  So a bad `coding-system-for-read`
    // signals too -- measured under GNU 31.0.90.
    let resolved_coding = resolve_pipe_process_coding_systems(
        coding,
        coding_variables.pipe(process_buffer_multibyteness(buffers, resolved_buffer)),
    );
    validate_resolved_process_coding_systems(coding_systems, resolved_coding, mode)?;
    let plist = copy_process_plist(plist)?;
    let (pipe_reader, pipe_writer) =
        crate::emacs_core::cloexec_pipe::os_pipe().map_err(|error| {
            signal(
                LispCondition::FileError,
                vec![Value::string(format!("Creating pipe: {error}"))],
            )
        })?;
    let pipe_reader = ChildOutputReader::Shared(pipe_reader);

    let id = processes.create_process_with_kind_lisp(
        name,
        resolved_buffer,
        LispString::from_utf8("pipe"),
        Vec::new(),
        ProcessKindWithoutDevice::Pipe,
        resolved_coding,
    );
    processes.sync_process_mark(buffers, id)?;
    if let Some(proc) = processes.get_mut(id) {
        proc.childp = contact;
        proc.thread = current_thread_handle(threads);
        proc.plist = plist;
        if !filter.is_nil() {
            proc.filter = filter;
        }
        if !sentinel.is_nil() {
            proc.sentinel = sentinel;
        }
        proc.coding_explicitly_set = coding_present;
        apply_connection_process_flags(proc, noquery, stop);
    }
    if let Some(proc) = processes.get_mut(id) {
        let io = proc.live_io_mut();
        io.set_child_stdout(Some(pipe_reader));
        io.set_module_pipe_writer(Some(pipe_writer));
    }
    if let Some(proc) = processes.get(id)
        && process_filter_accepts_output(proc)
        && let (Some(poller), Some(stdout)) = (
            processes.wait_backend.poller_arc(),
            proc.live_io().child_stdout(),
        )
    {
        ProcessManager::register_child_stdout_with_poller(
            &poller,
            processes.scheduler_withhold_table(),
            stdout,
            id,
        );
    }
    Ok(Value::make_process(id))
}

/// (make-serial-process &rest ARGS) -> process-or-nil
#[doc(hidden)]
pub(crate) fn builtin_make_serial_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    eval.sync_process_read_config_from_visible_variables();
    let coding_variables = read_connection_process_coding_variables(eval);
    let (processes, threads, mut buffers, coding_systems) =
        eval.processes_threads_buffer_view_and_coding_systems_mut();
    let result = builtin_make_serial_process_impl(
        processes,
        &mut buffers,
        threads,
        Some(coding_systems),
        coding_variables,
        args,
        symbol_mode,
    );
    initialize_created_process_output(eval, result)
}

pub(crate) fn builtin_make_serial_process_impl(
    processes: &mut ProcessManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    threads: &ThreadManager,
    coding_systems: Option<&neovm_text::emacs_core::coding::CodingSystemManager>,
    coding_variables: ConnectionProcessCodingVariables,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    if args.is_empty() {
        return Ok(Value::NIL);
    }
    check_keyword_arg_pairs(&args)?;

    let contact = Value::list(args.to_vec());
    let mut name: Option<LispString> = None;
    let mut port: Option<Value> = None;
    let mut port_name: Option<LispString> = None;
    let mut speed: Option<Value> = None;
    let mut buffer: Option<Value> = None;
    let mut filter = Value::NIL;
    let mut sentinel = Value::NIL;
    let mut coding = Value::NIL;
    let mut coding_present = false;
    let mut noquery = false;
    let mut stop = false;
    let mut plist = Value::NIL;

    let mut seen_keywords = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let key = &args[i];
        let value = args.get(i + 1).cloned().unwrap_or(Value::NIL);
        let Some(keyword) = ProcessKeyword::from_value(key) else {
            i += 2;
            continue;
        };
        if process_keyword_already_seen(&mut seen_keywords, keyword) {
            i += 2;
            continue;
        }
        match keyword {
            ProcessKeyword::Name => {
                name = Some(expect_process_name_lisp_string(&value)?);
            }
            ProcessKeyword::Port => {
                if value.is_nil() {
                    port = None;
                } else {
                    let string =
                        neovm_eval::emacs_core::builtins::expect_lisp_string(&value)?.clone();
                    port = Some(value);
                    port_name = Some(string);
                }
            }
            ProcessKeyword::Speed => speed = Some(value),
            ProcessKeyword::Buffer => buffer = Some(value),
            ProcessKeyword::Filter => filter = value,
            ProcessKeyword::Sentinel => sentinel = value,
            ProcessKeyword::Coding => {
                coding = value;
                coding_present = true;
            }
            ProcessKeyword::Noquery => noquery = value.is_truthy(),
            ProcessKeyword::Stop => stop = value.is_truthy(),
            ProcessKeyword::Plist => plist = value,
            _ => {}
        }
        i += 2;
    }

    // GNU checks the PORT before it looks at `:speed` at all
    // (src/process.c:3193-3200), so a missing or non-string port beats a
    // non-fixnum speed.  Measured, GNU 31.0.90:
    //   (make-serial-process :speed "x")          => (error "No port specified")
    //   (make-serial-process :port 1 :speed "x")  => (wrong-type-argument stringp 1)
    let (Some(port), Some(port_name)) = (port, port_name) else {
        return Err(signal("error", vec![Value::string("No port specified")]));
    };
    let Some(speed) = speed else {
        return Err(signal("error", vec![Value::string(":speed not specified")]));
    };
    if !speed.is_nil() && !speed.is_fixnum() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("fixnump"), speed],
        ));
    }
    let name = name.unwrap_or_else(|| port_name.clone());

    // GNU `serial_open`, src/process.c:3212 -- and everything below this line
    // is downstream of it.  A port that cannot be opened is reported before
    // the process buffer is created, before the coding chain runs and before
    // `serial-process-configure` is called, so `:buffer "x" :bytesize 5` on a
    // nonexistent port still reports `file-missing` and still leaves no buffer
    // named "x" behind.  All three orderings measured against GNU 31.0.90.
    let device = open_serial_port(port, &port_name)?;

    // GNU creates the buffer here (:3226), which is why a LATER failure
    // -- an undefined coding system, an invalid `:bytesize`, a `tcgetattr` on
    // something that is not a tty -- leaves the buffer behind even though it
    // unwinds the process record itself.
    let resolved_buffer = match buffer {
        Some(explicit) if !explicit.is_nil() => {
            parse_make_process_buffer_in_state(buffers, &explicit)?
        }
        _ => {
            let name_runtime = neovm_value::emacs_char::to_utf8_lossy(name.as_bytes());
            let id = buffers
                .find_buffer_by_name(&name_runtime)
                .unwrap_or_else(|| buffers.create_buffer(&name_runtime));
            Value::make_buffer(id)
        }
    };

    // GNU resolves and then validates through `setup_process_coding_systems`
    // (src/process.c:3277), the same two steps `make-pipe-process` takes.
    let resolved_coding = resolve_serial_process_coding_systems(coding, coding_variables.serial());
    validate_resolved_process_coding_systems(coding_systems, resolved_coding, mode)?;
    let plist = copy_process_plist(plist)?;

    // GNU `Fserial_process_configure (nargs, args)`, src/process.c:3284, whose
    // first act is to return without touching the device when the contact's
    // `:speed` is nil (:3098-3099, documented as "the serial port is not
    // configured any further").  That is measurable and not a shortcut: a
    // `:speed nil` port on `/dev/null` is created successfully, where the same
    // port with `:speed 9600` reports `Failed tcgetattr`.
    let childp = if process_contact_plist_get(contact, ProcessKeyword::Speed.value()).is_nil() {
        contact
    } else {
        configure_serial_device(&device, contact, contact)?
    };

    let id = processes.create_serial_process(name, resolved_buffer, device, resolved_coding);
    processes.sync_process_mark(buffers, id)?;
    if let Some(proc) = processes.get_mut(id) {
        proc.childp = childp;
        proc.thread = current_thread_handle(threads);
        proc.plist = plist;
        if !filter.is_nil() {
            proc.filter = filter;
        }
        if !sentinel.is_nil() {
            proc.sentinel = sentinel;
        }
        proc.coding_explicitly_set = coding_present;
        apply_connection_process_flags(proc, noquery, stop);
    }
    processes.register_serial_read_fd(id);
    Ok(Value::make_process(id))
}

/// (serial-process-configure &rest ARGS) -> nil
#[doc(hidden)]
pub(crate) fn builtin_serial_process_configure(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (processes, buffers) = eval.processes_and_buffer_view_mut();
    builtin_serial_process_configure_impl(processes, &buffers, args)
}

pub(crate) fn builtin_serial_process_configure_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    check_keyword_arg_pairs(&args)?;

    let contact = Value::list(args.to_vec());
    let process_designator = [
        ProcessKeyword::Process,
        ProcessKeyword::Name,
        ProcessKeyword::Buffer,
        ProcessKeyword::Port,
    ]
    .into_iter()
    .map(|keyword| process_contact_plist_get(contact, keyword.value()))
    .find(|value| !value.is_nil())
    .unwrap_or(Value::NIL);
    let id = resolve_get_process_designator_in_state(processes, buffers, &process_designator)?;
    let proc = processes
        .get_mut(id)
        .ok_or_else(|| signal_wrong_type_processp(Value::make_process(id)))?;
    if proc.kind != ProcessKind::Serial {
        return Err(signal("error", vec![Value::string("Not a serial process")]));
    }
    // GNU `Fserial_process_configure`, src/process.c:3098-3099: a contact whose
    // `:speed` is nil means "do not configure the port any further", so the
    // primitive returns before `serial_configure` and never touches the device.
    if process_contact_plist_get(proc.childp, ProcessKeyword::Speed.value()).is_nil() {
        return Ok(Value::NIL);
    }
    // GNU reaches the device through `p->outfd` (src/sysdep.c:3162, :3303).
    // A serial process that has been `delete-process`ed has no device left;
    // GNU would `tcgetattr` a closed descriptor and report `Failed tcgetattr`,
    // which is what an `EBADF` here produces too.
    let current = proc.childp;
    let result = match proc.live_io().serial_port() {
        Some(device) => configure_serial_device(device, current, contact),
        None => Err(signal_file_errno(
            "Failed tcgetattr",
            Value::NIL,
            libc::EBADF,
        )),
    };
    proc.childp = result?;
    Ok(Value::NIL)
}

/// (set-network-process-option PROCESS OPTION VALUE &optional NO-ERROR) -> t-or-nil
#[doc(hidden)]
pub(crate) fn builtin_set_network_process_option(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if (3..=4).contains(&args.len())
        && let Some(id) = pending_network_connect_id(&eval.processes(), args[0])?
    {
        eval.wait_while_network_process_connecting(id)?;
    }
    builtin_set_network_process_option_impl(eval.processes_mut(), args)
}

pub(crate) fn builtin_set_network_process_option_impl(
    processes: &mut ProcessManager,
    args: &[Value],
) -> EvalResult {
    if args.len() < 3 || args.len() > 4 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("set-network-process-option"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let id = resolve_live_process_or_wrong_type_in_manager(processes, &args[0])?;
    let proc = processes.get_mut(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    if proc.kind != ProcessKind::Network {
        return Err(signal(
            "error",
            vec![Value::string("Process is not a network process")],
        ));
    }

    if args[1].as_bare_symbol_name().is_none() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[1]],
        ));
    }
    let no_error = args.get(3).is_some_and(|v| v.is_truthy());
    let Some(keyword) = ProcessKeyword::from_value(&args[1]) else {
        return if no_error {
            Ok(Value::NIL)
        } else {
            Err(signal(
                "error",
                vec![Value::string("Unknown or unsupported option")],
            ))
        };
    };
    let Some(option) = NetworkSocketOption::from_keyword(keyword) else {
        return if no_error {
            Ok(Value::NIL)
        } else {
            Err(signal(
                "error",
                vec![Value::string("Unknown or unsupported option")],
            ))
        };
    };

    let spec = NetworkSocketOptionSpec {
        keyword,
        option,
        value: args[2],
    };
    apply_network_socket_option_to_process(proc, spec)?;
    proc.childp = process_contact_plist_put(proc.childp, args[1], args[2])?;
    Ok(Value::T)
}

// `start-process', `start-process-shell-command', `start-file-process' and
// `start-file-process-shell-command' are NOT here: GNU has no C version of
// any of them.  They are Lisp over `make-process' (which IS in C,
// src/process.c:1767) -- lisp/subr.el:3466, lisp/subr.el:5063,
// lisp/simple.el:5249 and lisp/subr.el:5076 -- and we load those files.
// DIVERGENCES.md 149 deleted the Rust subrs that used to shadow them.

/// (call-process PROGRAM &optional INFILE DESTINATION DISPLAY &rest ARGS)
///
/// Runs the command synchronously using `std::process::Command`, captures
/// output.  Returns the exit code as an integer.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_call_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    super::super::callproc::builtin_call_process(eval, args)
}

/// (call-process-shell-command COMMAND &optional INFILE DESTINATION DISPLAY &rest ARGS)
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_call_process_shell_command(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    super::super::callproc::builtin_call_process_shell_command(eval, args)
}

/// (process-file PROGRAM &optional INFILE DESTINATION DISPLAY &rest ARGS)
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_process_file(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    super::super::callproc::builtin_process_file(eval, args)
}

/// (process-file-shell-command COMMAND &optional INFILE DESTINATION DISPLAY &rest ARGS)
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_file_shell_command(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    super::super::callproc::builtin_process_file_shell_command(eval, args)
}

/// (call-process-region START END PROGRAM &optional DELETE DESTINATION DISPLAY &rest ARGS)
///
/// Pipes buffer region from START to END through PROGRAM.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_call_process_region(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    super::super::callproc::builtin_call_process_region(eval, args)
}

/// (delete-process PROCESS) -> nil
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_delete_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if args.len() > 1 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("delete-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let id = if let Some(process) = args.first() {
        if process.as_bare_symbol_name() == Some("message") {
            resolve_get_process_designator_in_state(
                &eval.processes(),
                &eval.edit.buffers,
                &Value::NIL,
            )?
        } else {
            resolve_get_process_designator_in_state(&eval.processes(), &eval.edit.buffers, process)?
        }
    } else {
        resolve_optional_process_or_current_buffer_in_state(
            &eval.processes(),
            &eval.edit.buffers,
            None,
        )?
    };
    let was_terminal = eval
        .processes()
        .get(id)
        .is_some_and(|proc| process_status_is_terminal_for_notify(&proc.status));
    let was_pending_notification = eval
        .processes()
        .get(id)
        .is_some_and(|proc| proc.status_notify_pending);
    eval.delete_process_running_its_sentinel(id, !was_terminal || was_pending_notification)?;
    Ok(Value::NIL)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_delete_process_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    if args.len() > 1 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("delete-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let id = if let Some(process) = args.first() {
        if process.as_bare_symbol_name() == Some("message") {
            resolve_get_process_designator_in_state(processes, buffers, &Value::NIL)?
        } else {
            resolve_get_process_designator_in_state(processes, buffers, process)?
        }
    } else {
        resolve_optional_process_or_current_buffer_in_state(processes, buffers, None)?
    };
    processes.delete_process(id);
    Ok(Value::NIL)
}

/// (continue-process &optional PROCESS CURRENT-GROUP) -> process-or-nil
#[doc(hidden)]
pub fn builtin_continue_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("continue-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let (id, _) = resolve_optional_process_with_explicit_return_in_state(
        &eval.processes(),
        &eval.edit.buffers,
        args.first(),
    )?;
    let (processes, buffers) = eval.processes_and_buffer_view_mut();
    let ret = builtin_continue_process_impl(processes, &buffers, args)?;
    if eval
        .processes()
        .get_any(id)
        .is_some_and(|proc| proc.kind == ProcessKind::Real && process_status_is_run(&proc.status))
    {
        eval.notify_process_status_sentinel(id)?;
    }
    Ok(ret)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_continue_process_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("continue-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let (id, ret) =
        resolve_optional_process_with_explicit_return_in_state(processes, buffers, args.first())?;
    // GNU's `Fcontinue_process` handles a network, serial or pipe process
    // before it resolves anything (src/process.c:7294-7315) and sets
    // `p->command' whether or not the connection is still listed -- hence
    // `get_any_mut'.  The signalling branch stays live-only: a retired REAL
    // process was rejected by the resolver above, as GNU's `p->infd < 0'
    // rejects it at :7087-7089.
    let is_live = processes.get(id).is_some();
    let mut continued = false;
    let mut resumed_reading = None;
    if let Some(proc) = processes.get_any_mut(id) {
        if matches!(
            proc.kind,
            ProcessKind::Network | ProcessKind::Pipe | ProcessKind::Serial
        ) {
            if proc.command == Value::T {
                resumed_reading = Some(process_filter_accepts_output(proc));
            }
            proc.command = Value::NIL;
            if proc.kind == ProcessKind::Serial {
                proc.status = ProcessStatusSymbol::Open.value();
            }
        } else if is_live {
            // GNU `process_send_signal(SIGCONT)` discards `raw_status_new`
            // before publishing `run`, so a queued stop transition cannot
            // overwrite the explicit continuation on the next status pass.
            proc.status_notify_pending = false;
            proc.pending_status = Value::NIL;
            proc.status = process_status_run_value();
            #[cfg(unix)]
            let _ =
                deliver_process_signal(proc, libc::SIGCONT, ProcessSignalRecipient::ProcessGroup);
            continued = true;
        }
    }
    if let Some(accepts_output) = resumed_reading {
        // GNU's `add_process_read_fd (p->infd)` for a stopped connection
        // (:7301-7305).
        processes.set_process_output_read_interest(id, accepts_output);
    }
    if continued {
        // GNU's `p->tick = ++process_tick;` at src/process.c:7178, between the
        // `pset_status (p, Qrun)` above and the `status_notify (NULL, NULL)`
        // at :7181 -- which `builtin_continue_process` runs, so the tick is
        // consumed in the same call.
        processes.record_status_change(StatusChangeSite::ProcessSendSignalSigcont, id);
    }
    Ok(ret)
}

/// (interrupt-process &optional PROCESS CURRENT-GROUP) -> process-or-nil
#[doc(hidden)]
pub(crate) fn builtin_interrupt_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("interrupt-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    eval.funcall_general(
        Value::symbol("run-hook-with-args-until-success"),
        vec![
            Value::symbol("interrupt-process-functions"),
            args.first().copied().unwrap_or(Value::NIL),
            args.get(1).copied().unwrap_or(Value::NIL),
        ],
    )
}

/// (kill-process &optional PROCESS CURRENT-GROUP) -> process-or-nil
#[doc(hidden)]
pub(crate) fn builtin_kill_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (processes, buffers) = eval.processes_and_buffer_view_mut();
    builtin_kill_process_impl(processes, &buffers, args)
}

pub(crate) fn builtin_kill_process_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("kill-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let (id, ret) =
        resolve_optional_process_with_explicit_return_in_state(processes, buffers, args.first())?;
    check_process_is_real_subprocess(processes, id)?;
    if let Some(proc) = processes.get_mut(id) {
        kill_real_process_child(proc, signal_kill_number());
    }
    Ok(ret)
}

/// (signal-process PROCESS SIGNAL &optional CURRENT-GROUP) -> int-or-nil
#[doc(hidden)]
pub(crate) fn builtin_signal_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("signal-process", &args, 2)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("signal-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    eval.funcall_general(
        Value::symbol("run-hook-with-args-until-success"),
        vec![
            Value::symbol("signal-process-functions"),
            args[0],
            args[1],
            args.get(2).copied().unwrap_or(Value::NIL),
        ],
    )
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_signal_process_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("signal-process", &args, 2)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("signal-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    // The type check precedes the liveness check here too: a retired pipe must
    // reach `signal_cannot_signal_process` below (GNU's `p->pid <= 0` at
    // src/process.c:7381-7382), not this early -1.
    if let Some(process) = args.first()
        && !process.is_nil()
        && is_stale_real_process_designator_in_manager(processes, process)
    {
        let _ = parse_signal_number(&args[1])?;
        return Ok(Value::fixnum(-1));
    }

    match resolve_signal_process_target_in_state(processes, buffers, args.first())? {
        SignalProcessTarget::Process(id) => {
            // Early child status, as in `internal-default-signal-process`:
            // GNU's async handler has already reaped an exited child.
            processes.reap_observed_child(id);
            // `get_any_mut`, matching `internal-default-signal-process` above:
            // GNU's `CHECK_PROCESS` + `XPROCESS (process)->pid`
            // (src/process.c:7379-7382) checks `pid <= 0` before validating
            // `sigcode` (:7385-7397).
            if let Some(proc) = processes.get_any_mut(id)
                && proc.kind != ProcessKind::Real
            {
                return Err(signal_cannot_signal_process(proc));
            }
            let signal_num = parse_signal_number(&args[1])?;
            if let Some(proc) = processes.get_any_mut(id) {
                return Ok(Value::fixnum(signal_process_or_unbacked_success(
                    proc,
                    signal_num.into(),
                    ProcessSignalRecipient::ImmediateProcess,
                ) as i64));
            }
            Ok(Value::fixnum(-1))
        }
        SignalProcessTarget::MissingNamedProcess => Ok(Value::NIL),
        SignalProcessTarget::Pid(pid) => {
            let signal_num = parse_signal_number(&args[1])?;
            // A numeric pid that names one of this World's live children is
            // reaped first, matching the handler: after the reap `kill` sees
            // no process and returns -1, as GNU does.
            if let Some(id) = processes.process_with_os_pid(pid) {
                processes.reap_observed_child(id);
            }
            Ok(Value::fixnum(
                sys::send_signal(pid, signal_num.into()) as i64
            ))
        }
    }
}

/// (stop-process &optional PROCESS CURRENT-GROUP) -> process-or-nil
#[doc(hidden)]
pub(crate) fn builtin_stop_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (processes, buffers) = eval.processes_and_buffer_view_mut();
    builtin_stop_process_impl(processes, &buffers, args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_stop_process_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("stop-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let (id, ret) =
        resolve_optional_process_with_explicit_return_in_state(processes, buffers, args.first())?;
    // GNU's `Fstop_process` special-cases a network, serial or pipe process
    // before it resolves anything (src/process.c:7267-7278): it sets
    // `p->command' to t and returns the process, with no liveness test at all.
    let is_live = processes.get(id).is_some();
    let recipient = process_signal_recipient(&args);
    let mut stopped_reading = false;
    if let Some(proc) = processes.get_any_mut(id) {
        if matches!(
            proc.kind,
            ProcessKind::Network | ProcessKind::Pipe | ProcessKind::Serial
        ) {
            stopped_reading = proc.command != Value::T;
            proc.command = Value::T;
        } else if is_live {
            #[cfg(unix)]
            let _ = deliver_process_signal(proc, libc::SIGTSTP, recipient);
        }
    }
    if stopped_reading {
        // GNU's `delete_read_fd (p->infd)` (:7273-7275).  A level-triggered
        // descriptor left registered with unread input wakes every wait with
        // nothing the stopped connection may read.
        processes.set_process_output_read_interest(id, false);
    }
    Ok(ret)
}

/// (quit-process &optional PROCESS CURRENT-GROUP) -> process-or-nil
#[doc(hidden)]
pub(crate) fn builtin_quit_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (processes, buffers) = eval.processes_and_buffer_view_mut();
    builtin_quit_process_impl(processes, &buffers, args)
}

pub(crate) fn builtin_quit_process_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("quit-process"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let (id, ret) =
        resolve_optional_process_with_explicit_return_in_state(processes, buffers, args.first())?;
    check_process_is_real_subprocess(processes, id)?;
    let recipient = process_signal_recipient(&args);
    if let Some(proc) = processes.get_mut(id) {
        // GNU's `quit-process' (src/process.c:7245-7265) reaches
        // `process_send_signal (process, SIGQUIT, current_group, 0)'.
        #[cfg(unix)]
        let _ = deliver_process_signal(proc, libc::SIGQUIT, recipient);
    }
    Ok(ret)
}

/// (process-attributes PID) -> alist-or-nil
#[doc(hidden)]
pub(crate) fn builtin_process_attributes(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("process-attributes", &args, 1)?;
    if let Some(default_directory) = visible_default_directory_lisp(eval) {
        let operation = Value::symbol("process-attributes");
        let handler = super::super::fileio::find_file_name_handler_lisp_for_eval(
            eval,
            &default_directory,
            operation,
        );
        if !handler.is_nil() {
            return eval.funcall_general(handler, vec![operation, args[0]]);
        }
    }
    // Early child status: GNU's SIGCHLD handler has already reaped its own
    // child before /proc is read, so a reaped child reports nil. Reap the
    // matching live child at this observation; a foreign zombie keeps "Z".
    let pid = cons_to_os_pid(args[0])?;
    if let Some(id) = eval.processes().process_with_os_pid(pid) {
        eval.processes_mut().reap_observed_child(id);
    }
    builtin_process_attributes_impl(eval, args)
}

/// The attributes of a process while they are being gathered.  They are kept
/// alive, because decoding a text can run Lisp.
pub(super) struct ProcessAttributeList<'a> {
    eval: &'a mut Context,
    attributes: Vec<Value>,
}

impl ProcessAttributeList<'_> {
    pub(super) fn add(&mut self, key: &'static str, value: Value) {
        let attribute = Value::cons(Value::symbol(key), value);
        self.eval.push_specpdl_root(attribute);
        self.attributes.push(attribute);
    }

    /// GNU: "Command name is encoded in locale-coding-system; decode it."
    pub(super) fn add_decoded(
        &mut self,
        key: &'static str,
        text: &ForeignBytes,
    ) -> Result<(), Flow> {
        let text =
            neovm_text::encoding::decode_system_message_in_context(self.eval, text.as_bytes())?;
        self.add(key, text);
        Ok(())
    }
}

/// The alist of what GATHER adds.  GNU puts each attribute in front of the
/// earlier ones.
fn process_attribute_list(
    eval: &mut Context,
    gather: impl FnOnce(&mut ProcessAttributeList<'_>) -> Result<(), Flow>,
) -> EvalResult {
    let roots = eval.save_specpdl_roots();
    let mut list = ProcessAttributeList {
        eval,
        attributes: Vec::new(),
    };
    let gathered = gather(&mut list);
    let attributes = list.attributes;
    let result = gathered.map(|()| Value::list(attributes.into_iter().rev().collect::<Vec<_>>()));
    eval.restore_specpdl_roots(roots);
    result
}

#[cfg(target_os = "macos")]
pub(crate) fn builtin_process_attributes_impl(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("process-attributes", &args, 1)?;
    let pid = cons_to_os_pid(args[0])?;
    darwin_attributes::attributes(eval, pid)
}

#[cfg(any(test, feature = "test-support", target_os = "macos"))]
#[path = "darwin_attributes.rs"]
mod darwin_attributes;

#[cfg(feature = "test-support")]
pub use darwin_attributes::elapsed_time;

#[cfg(not(target_os = "macos"))]
pub(crate) fn builtin_process_attributes_impl(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("process-attributes", &args, 1)?;
    let pid = cons_to_os_pid(args[0])?;
    if !sys::process_is_alive(pid) {
        return Ok(Value::NIL);
    }

    // GNU `ltime` (src/w32.c) always makes the list form.
    let output = if cfg!(windows) {
        LispTimeOutput::LegacyList
    } else {
        lisp_time_output_from_context(eval)?
    };

    // Gather attributes in GNU Linux `procfs_system_process_attributes`
    // (`src/sysdep.c:3588-3788`) order, then reverse once to match GNU's
    // `Fcons (Fcons (key, val), attrs)` prepending (just like
    // `darwin_attributes.rs`).
    process_attribute_list(eval, |attrs| {
        if let Some((euid, egid)) = sys::process_effective_ids(pid) {
            attrs.add("euid", Value::fixnum(euid as i64));
            if let Some(user) = sys::user_name(euid) {
                attrs.add("user", user.into_value_by_content());
            }
            attrs.add("egid", Value::fixnum(egid as i64));
            if let Some(group) = sys::group_name(egid) {
                attrs.add("group", group.into_value_by_content());
            }
        }

        let stat = sys::process_stat(pid).unwrap_or_else(|| sys::ProcStatSnapshot::fallback(pid));
        attrs.add_decoded("comm", &stat.comm)?;
        attrs.add("state", Value::string(stat.state));
        attrs.add("ppid", Value::fixnum(stat.ppid));
        attrs.add("pgrp", Value::fixnum(stat.pgrp));
        attrs.add("sess", Value::fixnum(stat.sess));
        attrs.add("ttname", Value::string(stat.ttname));
        attrs.add("tpgid", Value::fixnum(stat.tpgid));
        attrs.add("minflt", Value::fixnum(stat.minflt));
        attrs.add("majflt", Value::fixnum(stat.majflt));
        attrs.add("cminflt", Value::fixnum(stat.cminflt));
        attrs.add("cmajflt", Value::fixnum(stat.cmajflt));
        let hz = sys::clock_ticks_per_second();
        let cpu_time = |ticks: i64| output.from_ticks(Integer::from(ticks), Integer::from(hz));
        // GNU's Linux code converts the clock to HZ before it computes these.
        let wall_hz = if cfg!(windows) { 1_000_000 } else { hz };
        let wall_time = |secs, usecs| {
            output.from_ticks(
                secs_usecs_to_ticks(secs, usecs, wall_hz),
                Integer::from(wall_hz),
            )
        };
        attrs.add("utime", cpu_time(stat.utime_ticks));
        attrs.add("stime", cpu_time(stat.stime_ticks));
        let total_ticks = stat.utime_ticks.saturating_add(stat.stime_ticks);
        attrs.add("time", cpu_time(total_ticks));
        attrs.add("cutime", cpu_time(stat.cutime_ticks));
        attrs.add("cstime", cpu_time(stat.cstime_ticks));
        let total_child_ticks = stat.cutime_ticks.saturating_add(stat.cstime_ticks);
        attrs.add("ctime", cpu_time(total_child_ticks));
        let start_epoch_time = sys::boot_time_secs().map(|boot_secs| {
            let (start_rel_secs, start_rel_usecs) = ticks_to_secs_usecs(stat.start_ticks, hz);
            (boot_secs.saturating_add(start_rel_secs), start_rel_usecs)
        });
        let (start_secs, start_usecs) = start_epoch_time.unwrap_or((0, 0));
        attrs.add("start", wall_time(start_secs, start_usecs));
        let elapsed = match (now_epoch_secs_usecs(), start_epoch_time) {
            (Some(now), Some(start)) => nonnegative_time_diff(now, start),
            _ => (0, 0),
        };
        attrs.add("etime", wall_time(elapsed.0, elapsed.1));
        let elapsed_secs = elapsed.0 as f64 + (elapsed.1 as f64 / 1_000_000.0);
        let total_cpu_secs = if hz > 0 {
            (total_ticks as f64) / (hz as f64)
        } else {
            0.0
        };
        let pcpu = if elapsed_secs > 0.0 {
            (total_cpu_secs * 100.0) / elapsed_secs
        } else {
            0.0
        };
        attrs.add(
            "pcpu",
            Value::make_float(if pcpu.is_finite() { pcpu.max(0.0) } else { 0.0 }),
        );
        attrs.add("pri", Value::fixnum(stat.pri));
        attrs.add("nice", Value::fixnum(stat.nice));
        attrs.add("thcount", Value::fixnum(stat.thcount));
        attrs.add("vsize", Value::fixnum(stat.vsize / 1024));
        attrs.add("rss", Value::fixnum(stat.rss));
        let pmem = sys::total_memory_kb()
            .filter(|mem_total_kb| *mem_total_kb > 0)
            .map(|mem_total_kb| (stat.rss as f64 * 100.0) / mem_total_kb as f64)
            .unwrap_or(0.0);
        attrs.add(
            "pmem",
            Value::make_float(if pmem.is_finite() { pmem.max(0.0) } else { 0.0 }),
        );
        if let Some(args) = sys::process_cmdline(pid, &stat.comm) {
            attrs.add_decoded("args", &args)?;
        }
        Ok(())
    })
}

/// GNU's `CONS_TO_INTEGER (x, pid_t, pid)` (src/lisp.h:4188-4191) -- the one
/// conversion from a Lisp NUMBER to an OS pid, shared by `Fprocess_attributes`
/// and `internal-default-signal-process` (src/process.c:7375-7376).
///
/// It is `cons_to_signed` over `pid_t`'s FULL signed range, so a NEGATIVE
/// result is in domain: at the POSIX level `kill (-pgid, sig)` signals a
/// process GROUP, and GNU relies on that rather than range-checking the
/// argument.  Non-numbers are the caller's business -- `Fprocess_attributes`
/// raises `numberp` here, while `internal-default-signal-process` sends them
/// to `get_process` instead (:7369-7370) -- so the `numberp` arm below is only
/// reachable from the former.
pub(super) fn cons_to_os_pid(value: Value) -> Result<i64, Flow> {
    let pid = match value.kind() {
        ValueKind::Fixnum(n) => n,
        ValueKind::Veclike(VecLikeType::Bignum) => i64::try_from(value.as_bignum().unwrap())
            .map_err(|_| signal_process_attributes_pid_range_error())?,
        ValueKind::Float => {
            let f = value.xfloat();
            if !f.is_finite()
                || f.fract() != 0.0
                || f < process_id_min() as f64
                || f > process_id_max() as f64
            {
                return Err(signal_process_attributes_pid_range_error());
            }
            f as i64
        }
        _ => return Err(signal_wrong_type_numberp(value)),
    };
    if pid < process_id_min() || pid > process_id_max() {
        return Err(signal_process_attributes_pid_range_error());
    }
    Ok(pid)
}

pub(super) fn process_id_min() -> i64 {
    cfg_select! {
        unix => { libc::pid_t::MIN as i64 }
        _ => { i32::MIN as i64 }
    }
}

pub(super) fn process_id_max() -> i64 {
    cfg_select! {
        unix => { libc::pid_t::MAX as i64 }
        _ => { i32::MAX as i64 }
    }
}

/// (make-process &rest ARGS) -> process-or-nil
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_make_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    if !args.is_empty() {
        check_keyword_arg_pairs(&args)?;
        if make_process_keyword_arg(&args, ProcessKeyword::FileHandler).is_truthy() {
            let default_directory = visible_default_directory_lisp(eval);
            if let Some(default_directory) = default_directory {
                let operation = Value::symbol("make-process");
                let handler = super::super::fileio::find_file_name_handler_lisp_for_eval(
                    eval,
                    &default_directory,
                    operation,
                );
                if !handler.is_nil() {
                    let mut call_args = Vec::with_capacity(args.len() + 1);
                    call_args.push(operation);
                    call_args.extend_from_slice(&args);
                    return eval.funcall_general(handler, call_args);
                }
            }
        }
    }

    let use_pty =
        process_connection_type_is_pty(eval.variables(), eval.edit.buffers.current_buffer());
    // Encoding the directory can run Lisp, so it comes before the search
    // captures unrooted values.
    let subprocess_cwd = super::super::callproc::subprocess_default_directory(eval)?;
    let child_environment = Some(super::super::environment::ChildEnvironment::materialize(
        eval,
        subprocess_cwd.as_deref(),
    ));
    let coding_environment = make_process_coding_environment(eval, &args)?;
    eval.sync_process_read_config_from_visible_variables();

    // `find-operation-coding-system` and `ENCODE_FILE` during executable
    // resolution can allocate and run Lisp hooks, so keep every live argument,
    // coding-environment slot, and parsed keyword value rooted across lookup
    // and process creation.
    let process = {
        let mut roots = super::super::fileio::NativeFileRoots::enter(eval);
        for arg in args {
            roots.root_value(*arg);
        }
        roots.root_value(coding_environment.coding_system_for_read);
        roots.root_value(coding_environment.coding_system_for_write);
        roots.root_value(coding_environment.default_process_coding_system);
        roots.root_value(coding_environment.operation_coding_system);

        let parsed = {
            let (_processes, _threads, mut buffers, _coding_systems) = roots
                .context()
                .processes_threads_buffer_view_and_coding_systems_mut();
            ParsedMakeProcessRequest::parse(&mut buffers, args, use_pty)?
        };
        let Some(parsed) = parsed else {
            return Ok(Value::NIL);
        };
        parsed.root_values(&mut roots);

        let executable = if parsed.program.is_empty() {
            None
        } else {
            Some(
                ExecutableSearch::resolve_in_context(
                    roots.context(),
                    &parsed.program,
                    ExecutableLookupMode::MakeProcess,
                )?
                .to_encoded_lisp_bytes(),
            )
        };

        let (processes, threads, mut buffers, coding_systems) = roots
            .context()
            .processes_threads_buffer_view_and_coding_systems_mut();
        finish_make_process_in_state(
            processes,
            &mut buffers,
            threads,
            parsed,
            child_environment,
            executable,
            subprocess_cwd,
            Some(coding_systems),
            coding_environment,
            symbol_mode,
        )
    };
    initialize_created_process_output(eval, process)
}

/// Read the ambient half of GNU's `Fmake_process` coding chain, including the
/// one step that can run Lisp.
///
/// `(find-operation-coding-system 'start-process NAME BUFFER COMMAND...)` is
/// asked only when the chain would reach it and only when there is a PROGRAM to
/// match, because `start-process` has `target-idx` 2 (src/coding.c:11784) --
/// the alist is matched against the program, not against the process name
/// (measured: an entry keyed on the name does not fire).  GNU guards the call
/// the same way at src/process.c:1970.
pub(super) fn make_process_coding_environment(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> Result<MakeProcessCodingEnvironment, Flow> {
    let mut env = MakeProcessCodingEnvironment {
        coding_system_for_read: eval.visible_variable_value_or_nil("coding-system-for-read"),
        coding_system_for_write: eval.visible_variable_value_or_nil("coding-system-for-write"),
        default_process_coding_system: eval
            .visible_variable_value_or_nil("default-process-coding-system"),
        operation_coding_system: Value::NIL,
    };
    let coding = make_process_keyword_arg(args, ProcessKeyword::Coding);
    if !make_process_consults_coding_alist(coding, env)
        || eval
            .visible_variable_value_or_nil("process-coding-system-alist")
            .is_nil()
    {
        return Ok(env);
    }
    let command = make_process_keyword_arg(args, ProcessKeyword::Command);
    if !command.is_cons() {
        return Ok(env);
    }

    let name = make_process_keyword_arg(args, ProcessKeyword::Name);
    let buffer_arg = make_process_keyword_arg(args, ProcessKeyword::Buffer);
    // GNU has already run `Fget_buffer_create` on `:buffer` by this point
    // (src/process.c:1849-1851), so a function-valued alist entry sees the
    // buffer object rather than its name.
    let buffer = if buffer_arg.is_nil() {
        Value::NIL
    } else {
        parse_make_process_buffer(eval, &buffer_arg)?
    };

    let mut operation_args = vec![Value::symbol("start-process"), name, buffer];
    let mut rest = command;
    while rest.is_cons() {
        operation_args.push(rest.cons_car());
        rest = rest.cons_cdr();
    }

    // Root every heap value: a function-valued alist entry runs arbitrary Lisp
    // and can trigger GC.
    let roots = eval.save_specpdl_roots();
    for value in &operation_args {
        eval.push_specpdl_root(*value);
    }
    let result = neovm_eval::emacs_core::builtins::builtin_find_operation_coding_system(
        eval,
        &operation_args,
    );
    eval.restore_specpdl_roots(roots);
    env.operation_coding_system = result?;
    Ok(env)
}

/// The first value a `make-process`-shaped keyword list gives for KEYWORD, or
/// nil -- GNU's `plist_get (contact, ...)`, which every one of `Fmake_process`'s
/// reads goes through (src/process.c:1849-1910).
pub(super) fn make_process_keyword_arg(args: &[Value], keyword: ProcessKeyword) -> Value {
    let mut i = 0usize;
    while i + 1 < args.len() {
        if ProcessKeyword::from_value(&args[i]) == Some(keyword) {
            return args[i + 1];
        }
        i += 2;
    }
    Value::NIL
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_make_process_impl(
    processes: &mut ProcessManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    threads: &ThreadManager,
    args: &[Value],
    default_use_pty: bool,
    mode: SymbolMode,
) -> EvalResult {
    let Some(parsed) = ParsedMakeProcessRequest::parse(buffers, args, default_use_pty)? else {
        return Ok(Value::NIL);
    };
    finish_make_process_in_state(
        processes,
        buffers,
        threads,
        parsed,
        None,
        None,
        None,
        None,
        MakeProcessCodingEnvironment::unbound(),
        mode,
    )
}

struct ParsedMakeProcessRequest {
    name: LispString,
    buffer: Option<Value>,
    program: LispString,
    argv: Vec<LispString>,
    filter: Value,
    sentinel: Value,
    use_pty: bool,
    stderr_target: Value,
    coding_val: Option<Value>,
    noquery: bool,
}

impl ParsedMakeProcessRequest {
    fn root_values(&self, roots: &mut super::super::fileio::NativeFileRoots<'_>) {
        roots.root_string_properties(&self.name);
        roots.root_string_properties(&self.program);
        for arg in &self.argv {
            roots.root_string_properties(arg);
        }
        if let Some(buffer) = self.buffer {
            roots.root_value(buffer);
        }
        roots.root_value(self.filter);
        roots.root_value(self.sentinel);
        roots.root_value(self.stderr_target);
        if let Some(coding) = self.coding_val {
            roots.root_value(coding);
        }
    }

    fn parse(
        buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
        args: &[Value],
        default_use_pty: bool,
    ) -> Result<Option<Self>, Flow> {
        if args.is_empty() {
            return Ok(None);
        }
        check_keyword_arg_pairs(args)?;

        let mut name: Option<LispString> = None;
        let mut buffer: Option<Value> = None;
        let mut command: Option<Vec<LispString>> = None;
        let mut filter = Value::NIL;
        let mut sentinel = Value::NIL;
        let mut connection_type: Option<Value> = None;
        let mut stderr_target = Value::NIL;
        let mut coding_val: Option<Value> = None;
        let mut noquery = false;
        let mut stop_val = Value::NIL;

        let mut seen_keywords = Vec::new();
        let mut i = 0usize;
        while i < args.len() {
            let key = &args[i];
            let value = args.get(i + 1).cloned().unwrap_or(Value::NIL);
            let Some(keyword) = ProcessKeyword::from_value(key) else {
                i += 2;
                continue;
            };
            if process_keyword_already_seen(&mut seen_keywords, keyword) {
                i += 2;
                continue;
            }
            match keyword {
                ProcessKeyword::Name => name = Some(expect_process_name_lisp_string(&value)?),
                ProcessKeyword::Buffer => {
                    buffer = Some(parse_make_process_buffer_in_state(buffers, &value)?)
                }
                ProcessKeyword::Command => command = Some(parse_make_process_command(&value)?),
                ProcessKeyword::Filter => filter = value,
                ProcessKeyword::Sentinel => sentinel = value,
                ProcessKeyword::ConnectionType => connection_type = Some(value),
                ProcessKeyword::Stderr => stderr_target = value,
                ProcessKeyword::Coding => coding_val = Some(value),
                ProcessKeyword::Noquery => noquery = value.is_truthy(),
                ProcessKeyword::Stop => stop_val = value,
                _ => {}
            }
            i += 2;
        }

        let Some(name) = name else {
            return Err(signal(
                "error",
                vec![Value::string("Missing :name keyword parameter")],
            ));
        };

        // Determine PTY vs pipe exactly as GNU's `is_pty_from_symbol` does:
        // nil inherits `process-connection-type`; only `pipe` and `pty` are
        // accepted explicit symbols.
        //
        // GNU's `Fmake_process` (src/process.c) decides STDIN/STDOUT's pty-vs-pipe
        // *solely* from `:connection-type` / `process-connection-type` and stores it
        // in `pty_in`/`pty_out`.  Supplying `:stderr` only routes the child's
        // *stderr* to a separate pipe process (`stderrproc`); it does NOT flip
        // stdin/stdout to a pipe.  In `create_process`, the pty is allocated when
        // `pty_in || pty_out`, stdin/stdout use the pty channels, and the stderr
        // pipe is wired through a wholly separate `forkerr` fd.  Hence with the
        // default connection-type (pty) and `:stderr`, GNU reports
        // `(process-tty-name p 'stdout)` => "/dev/pts/N" and `'stderr` => nil.
        //
        // The previous code wrongly forced `use_pty = false` whenever `:stderr` was
        // given, downgrading stdout from a pty to a pipe and diverging from GNU.
        let use_pty =
            resolve_process_connection_type_use_pty(connection_type.as_ref(), default_use_pty)?;

        let command = command.unwrap_or_default();
        if !stop_val.is_nil() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("null"), stop_val],
            ));
        }
        // NOTE: `:coding` is deliberately NOT validated here.  GNU validates the
        // RESOLVED pair, and it does so inside `create_process`, after the program
        // has been found -- measured, `(make-process :coding 'no-such-xyz :command
        // '("no-such-program-xyz"))` signals `file-missing`, not
        // `coding-system-error`.  The check now lives beside the resolver below.
        let (program, argv) = if command.is_empty() {
            (LispString::from_utf8(""), Vec::new())
        } else {
            (command[0].clone(), command[1..].to_vec())
        };

        Ok(Some(Self {
            name,
            buffer,
            program,
            argv,
            filter,
            sentinel,
            use_pty,
            stderr_target,
            coding_val,
            noquery,
        }))
    }
}

#[allow(clippy::too_many_arguments)] // process creation keeps host/runtime services independently borrowed
fn finish_make_process_in_state(
    processes: &mut ProcessManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    threads: &ThreadManager,
    parsed: ParsedMakeProcessRequest,
    child_environment: Option<super::super::environment::ChildEnvironment>,
    executable: Option<LispString>,
    subprocess_cwd: Option<PathBuf>,
    coding_systems: Option<&neovm_text::emacs_core::coding::CodingSystemManager>,
    coding_environment: MakeProcessCodingEnvironment,
    mode: SymbolMode,
) -> EvalResult {
    let ParsedMakeProcessRequest {
        name,
        buffer,
        program,
        argv,
        filter,
        sentinel,
        use_pty,
        stderr_target,
        coding_val,
        noquery,
    } = parsed;

    // GNU resolves the pair at src/process.c:1950-2008 and only validates it
    // later, inside `create_process` -> `setup_process_coding_systems` ->
    // `setup_coding_system` (src/process.c:2277, src/coding.c:5678).  That
    // ordering is measurable and this is the point that reproduces it: a
    // program that cannot be found still signals `file-missing` first, an
    // undefined coding system signals `coding-system-error`, and neither leaves
    // a process behind.
    let resolved_coding =
        resolve_make_process_coding_systems(coding_val.unwrap_or(Value::NIL), coding_environment);
    validate_process_coding_component(coding_systems, resolved_coding.decode, mode)?;
    validate_process_coding_component(coding_systems, resolved_coding.encode, mode)?;
    let stderrproc = if stderr_target.is_nil() {
        Value::NIL
    } else if let Some(stderr_id) = process_value_to_id(&stderr_target) {
        // An existing process (object or legacy id) is reused as the stderr
        // pipe; GNU requires it to be a pipe process.
        let stderr_proc = processes
            .get_any(stderr_id)
            .ok_or_else(|| signal_wrong_type_processp(stderr_target))?;
        if stderr_proc.kind != ProcessKind::Pipe {
            return Err(signal(
                "error",
                vec![Value::string("Process is not a pipe process")],
            ));
        }
        Value::make_process(stderr_id)
    } else {
        builtin_make_pipe_process_impl(
            processes,
            buffers,
            threads,
            coding_systems,
            // GNU builds this pipe with `CALLN (Fmake_pipe_process, ...)`
            // (src/process.c:1883), so the stderr pipe runs the PIPE chain --
            // it is not handed `Fmake_process`'s answer.  Measured: a
            // `coding-system-for-read` binding decodes the child's stderr.
            coding_environment.connection_variables(),
            &[
                ProcessKeyword::Name.value(),
                Value::heap_string(name.concat(&LispString::from_unibyte(b" stderr".to_vec()))),
                ProcessKeyword::Buffer.value(),
                stderr_target,
                ProcessKeyword::Noquery.value(),
                Value::bool_val(noquery),
            ],
            mode,
        )?
    };
    let id = processes.create_process_lisp_resolved(
        name,
        buffer.unwrap_or(Value::NIL),
        program,
        argv,
        executable,
        resolved_coding,
    );
    processes.sync_process_mark(buffers, id)?;

    // GNU `make_process` (src/process.c) initialises every process's locking
    // thread to the creating thread (`pset_thread (p, Fcurrent_thread ())`),
    // so `process-thread` returns that thread rather than nil.  The network /
    // serial / pipe creators already do this; the subprocess path must too.
    // GNU `create_process` also locks the child's descriptors to that thread
    // (`set_proc_thread`, src/process.c:2272); only a subprocess gets this.
    let initial_lock = ProcessReadLock::Thread(threads.current_thread_id());
    if let Some(proc) = processes.get_mut(id) {
        proc.thread = current_thread_handle(threads);
        proc.read_lock = initial_lock;
    }
    processes.sync_fd_wait_process(id, initial_lock);

    // Set filter and sentinel if provided.
    if !filter.is_nil()
        && let Some(proc) = processes.get_mut(id)
    {
        proc.filter = filter;
    }
    if !sentinel.is_nil()
        && let Some(proc) = processes.get_mut(id)
    {
        proc.sentinel = sentinel;
    }
    if !stderrproc.is_nil()
        && let Some(proc) = processes.get_mut(id)
    {
        proc.stderrproc = stderrproc;
    }
    #[cfg(windows)]
    if let Some(stderr_id) = stderrproc.as_process_id()
        && let Some(stderr_proc) = processes.get_mut(stderr_id)
    {}
    if let Some(proc) = processes.get_mut(id) {
        proc.default_directory = subprocess_cwd;
        if noquery {
            proc.exit_query_policy = ExitQueryPolicy::NoQuery;
        }
    }

    // The pair resolved above is installed unconditionally: there is no branch
    // in which a real subprocess keeps a coding system nobody resolved.  GNU
    // does NOT run these through `coding_inherit_eol_type` here (unlike
    // `set-process-coding-system`).
    //
    // `coding_explicitly_set` stays a record of whether the CALLER passed
    // `:coding`, because a PTY status heuristic keys off it; the resolver
    // answering for an absent `:coding` must not look like an explicit one.
    if let Some(proc) = processes.get_mut(id) {
        proc.coding_decode = resolved_coding.decode;
        proc.coding_encode = resolved_coding.encode;
        proc.coding_explicitly_set = coding_val.is_some_and(|coding| !coding.is_nil());
    }

    match processes.spawn_child_with_environment(id, use_pty, child_environment) {
        Ok(ChildSpawnOutcome::Spawned) => {}
        // GNU's parent never sees the exec failure: the forked child reports it
        // on its own stderr and exits 127/126 (src/callproc.c:1206-1216), so
        // `make-process` returns a live process object that dies immediately.
        Ok(ChildSpawnOutcome::ExecFailed(errno)) => {
            processes.set_child_status_pending(
                id,
                process_status_exit_value(ChildSpawnOutcome::exec_failure_exit_code(errno)),
            );
        }
        // A launcher failure proper -- no pty could be allocated, the record
        // vanished.  The pipe path still reports a failed exec this way; that
        // asymmetry is measured but not reproduced, see DIVERGENCES.md 174.
        Err(e) => {
            return Err(signal(
                LispCondition::FileMissing,
                vec![Value::string("Doing vfork"), Value::string(e)],
            ));
        }
    }

    Ok(Value::make_process(id))
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) struct AcceptProcessOutputRequest {
    pub(super) wait: ProcessOutputWaitRequest,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(super) target_process: Option<ProcessId>,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(super) just_this_one: bool,
}

impl AcceptProcessOutputRequest {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn wait_timing_is_poll(self) -> bool {
        self.wait.timing().is_poll()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn wait_timing_is_finite(self) -> bool {
        self.wait.timing().is_finite()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn wait_timing_is_forever(self) -> bool {
        self.wait.timing().is_forever()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn completes_on_any_process_activity(self) -> bool {
        self.target_process.is_none()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn completes_on_target_process_activity(self, process: ProcessId) -> bool {
        self.target_process == Some(process)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn services_only_target_process_output(self) -> bool {
        self.just_this_one
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn parse_accept_process_output_request(
    processes: &mut ProcessManager,
    args: &[Value],
) -> Result<Option<AcceptProcessOutputRequest>, Flow> {
    if args.len() > 4 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("accept-process-output"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let target_id = if let Some(process) = args.first()
        && !process.is_nil()
    {
        if let Some(id) = resolve_live_process_designator_in_manager(processes, process) {
            Some(id)
        } else if is_stale_process_id_designator_in_manager(processes, process) {
            // GNU `Faccept_process_output` (src/process.c:4896-4964) accepts
            // any process object — including already-exited or deleted
            // processes — validates `seconds`/`millisec`, and enters
            // `wait_reading_process_output`, where loop-top `timer_check` runs
            // before the non-running `wait_proc` break (:5487-5506, :5561-5601).
            process_value_to_id(process)
        } else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("processp"), *process],
            ));
        }
    } else {
        None
    };

    if let Some(seconds) = args.get(1) {
        if let Some(milliseconds) = args.get(2) {
            if !milliseconds.is_nil() && !milliseconds.is_fixnum() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("fixnump"), *milliseconds],
                ));
            }
            if milliseconds.is_nil() {
                if !seconds.is_nil() && !seconds.is_number() {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("numberp"), *seconds],
                    ));
                }
            } else if !seconds.is_nil() && !seconds.is_fixnum() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("fixnump"), *seconds],
                ));
            }
        } else if !seconds.is_nil() && !seconds.is_number() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("numberp"), *seconds],
            ));
        }
    }

    let just_this_one = target_id.is_some() && args.get(3).is_some_and(|value| value.is_truthy());
    let allow_timers = if target_id.is_some() {
        !args.get(3).is_some_and(|v| v.is_fixnum())
    } else {
        true
    };
    let milliseconds_supplied = args.get(2).is_some_and(|value| !value.is_nil());
    let positive_timeout = accept_process_output_positive_timeout(args);
    let timing = if let Some(timeout) = positive_timeout {
        ProcessOutputWaitTiming::For(timeout)
    } else if target_id.is_some()
        && !milliseconds_supplied
        && args.get(1).is_none_or(|value| value.is_nil())
    {
        ProcessOutputWaitTiming::Forever
    } else {
        ProcessOutputWaitTiming::Poll
    };
    Ok(Some(AcceptProcessOutputRequest {
        wait: ProcessOutputWaitRequest::new(timing, target_id, just_this_one, allow_timers),
        target_process: target_id,
        just_this_one,
    }))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn accept_process_output_positive_timeout(args: &[Value]) -> Option<Duration> {
    let total_seconds = if let Some(milliseconds) = args.get(2).filter(|value| !value.is_nil()) {
        let milliseconds = milliseconds.as_fixnum().unwrap_or(0) as f64 / 1000.0;
        let seconds = args
            .get(1)
            .filter(|value| !value.is_nil())
            .and_then(|value| value.as_fixnum())
            .unwrap_or(0) as f64;
        seconds + milliseconds
    } else if let Some(seconds) = args.get(1).filter(|value| !value.is_nil()) {
        seconds
            .as_fixnum()
            .map(|value| value as f64)
            .or_else(|| seconds.as_float())
            .unwrap_or(0.0)
    } else {
        return None;
    };

    match crate::emacs_core::timer::WaitTimeout::from(total_seconds) {
        crate::emacs_core::timer::WaitTimeout::For(timeout) => Some(timeout),
        crate::emacs_core::timer::WaitTimeout::Poll
        | crate::emacs_core::timer::WaitTimeout::Forever => None,
    }
}

/// Encode a subprocess write with the current evaluator's coding definitions.
fn encode_process_send_input_in_context(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    id: ProcessId,
    input: LispString,
) -> Result<LispString, Flow> {
    let configured = eval
        .processes()
        .get_any(id)
        .ok_or_else(|| signal_process_not_running_in_manager(&eval.processes(), id))?
        .coding_encode;
    let configured = configured
        .as_bare_symbol_id()
        .filter(|&symbol| symbol != neovm_value::intern::intern("nil"))
        .unwrap_or_else(|| neovm_value::intern::intern("utf-8-unix"));
    let configured = neovm_text::encoding::RuntimeCodingSystem::from_symbol(configured);
    let eol_conversion = eval.eol_conversion();
    let (processes, coding_systems) = eval.processes_and_coding_systems_mut();
    let state = &mut processes
        .get_any_mut(id)
        .expect("process was resolved above")
        .encoding_state;
    let reported = state.select_input(
        coding_systems,
        configured,
        input.is_multibyte(),
        eol_conversion,
    )?;
    let coding = state
        .coding()
        .expect("input selection requires a descriptor");
    eval.set_variable("last-coding-system-used", Value::symbol(reported.symbol()));
    let encoded = neovm_text::encoding::encode_process_text_in_context(eval, input, coding, id)?;
    Ok(LispString::from_unibyte(encoded))
}

/// (process-send-string PROCESS STRING) -> nil
#[doc(hidden)]
pub(crate) fn builtin_process_send_string(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("process-send-string", &args, 2)?;
    let input = args[1]
        .as_lisp_string()
        .cloned()
        .ok_or_else(|| signal_wrong_type_string(args[1]))?;
    if let Some(id) = process_value_to_id(&args[0])
        && is_stale_process_id_designator_in_manager(&eval.processes(), &args[0])
    {
        return Err(signal_process_not_running_in_manager(&eval.processes(), id));
    }
    let id =
        resolve_get_process_designator_in_state(&eval.processes(), &eval.edit.buffers, &args[0])?;
    eval.wait_while_network_process_connecting(id)?;
    // GNU `send_process` (`src/process.c:6722`) calls
    // `wait_for_tls_negotiation (proc)` BEFORE `update_status (p)` and the
    // `p->status != Qrun` check so a failing async handshake signals instead
    // of queueing and dropping user data.
    eval.wait_for_nonblocking_tls_negotiation(id)?;
    // GNU `send_process` runs `update_status` (:6725-6726) before it tests
    // `p->status`, and by then `handle_child_signal` has already recorded a
    // child that exited.  This port makes the recording here.
    if eval
        .processes_mut()
        .observe(UpdateStatusSite::SendProcess, id)
        .is_some_and(|observed| !observed.allows_send())
    {
        return Err(signal_process_not_running_in_manager(&eval.processes(), id));
    }
    let encoded = encode_process_send_input_in_context(eval, id, input)?;
    eval.send_process_input_reentrant(id, &encoded)?;
    Ok(Value::NIL)
}

/// The `ProcessManager`-only spelling of `process-send-string`, for unit
/// fixtures that have no `Context`.
///
/// `#[cfg(any(test, feature = "test-support"))]` since entry 143: with no `Context` there is no
/// `inhibit-eol-conversion' to read, so it names `EolConversion::Enabled`
/// below.  A production caller must not be able to inherit that assumption by
/// reaching for the shorter spelling.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_send_string_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-send-string", &args, 2)?;
    let input = args[1]
        .as_lisp_string()
        .cloned()
        .ok_or_else(|| signal_wrong_type_string(args[1]))?;
    if let Some(id) = process_value_to_id(&args[0])
        && is_stale_process_id_designator_in_manager(processes, &args[0])
    {
        return Err(signal_process_not_running_in_manager(processes, id));
    }
    let id = resolve_get_process_designator_in_state(processes, buffers, &args[0])?;
    if processes
        .observe(UpdateStatusSite::SendProcess, id)
        .is_some_and(|observed| !observed.allows_send())
    {
        return Err(signal_process_not_running_in_manager(processes, id));
    }
    // GNU `send_process` (src/process.c) encodes the data through the process's
    // ENCODE coding system before writing it to the child's fd, applying both
    // character-code and EOL conversion.  Encode the input here so a process
    // whose output coding requests CRLF/CR (e.g. `dos`/`mac`/`utf-8-dos`) sends
    // the converted bytes; binary/raw-text encode systems pass the bytes
    // through unchanged.
    let encoded = encode_process_send_input(
        processes,
        id,
        &input,
        neovm_text::emacs_core::coding::EolConversion::Enabled,
    );
    if !processes.send_input(id, &encoded)? {
        return Err(signal("error", vec![Value::string("Process not found")]));
    }
    Ok(Value::NIL)
}

/// (process-status PROCESS) -> symbol
#[doc(hidden)]
pub(crate) fn builtin_process_status(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (processes, buffers) = eval.processes_and_buffer_view_mut();
    builtin_process_status_impl(processes, &buffers, args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_status_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-status", &args, 1)?;
    let Some(id) = resolve_process_for_status_in_state(processes, buffers, &args[0])? else {
        return Ok(Value::NIL);
    };
    // GNU `Fprocess_status` runs `update_status` when `raw_status_new` is set
    // (src/process.c:1188-1189), and `raw_status_new` is already set by then
    // because `handle_child_signal` recorded it from the SIGCHLD handler
    // (:7746-7747).  This port cannot record from a handler, so `observe`
    // makes GNU's recording here instead -- see `process/child_status.rs`.
    // `process-live-p` rides on this one: lisp/subr.el:3538-3540 defines it
    // as `(memq (process-status process) '(run open listen connect stop))`.
    match processes.observe(UpdateStatusSite::ProcessStatus, id) {
        Some(observed) => Ok(observed.public_status_symbol()),
        None => Ok(Value::NIL),
    }
}

/// (process-exit-status PROCESS) -> integer
#[doc(hidden)]
pub(crate) fn builtin_process_exit_status(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_exit_status_impl(eval.processes_mut(), args)
}

pub(crate) fn builtin_process_exit_status_impl(
    processes: &mut ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-exit-status", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    // GNU `Fprocess_exit_status` runs `update_status` too (src/process.c:
    // 1212-1213), on a record `handle_child_signal` has already made.  Same
    // recording as `builtin_process_status_impl`; see `child_status.rs`.
    let observed = processes
        .observe(UpdateStatusSite::ProcessExitStatus, id)
        .ok_or_else(|| signal_wrong_type_processp(args[0]))?;
    let status = observed.settled_status();
    let proc = observed.process();
    match ProcessStatusSymbol::from_status_value(status) {
        Some(ProcessStatusSymbol::Exit) => Ok(Value::fixnum(process_status_code_value(status))),
        // GNU `Fprocess_exit_status` (`src/process.c:1214-1216`) returns
        // `XCAR (XCDR (p->status))` for any cons status, preserving string
        // failure reasons such as `"TLS negotiation failed"`.
        Some(ProcessStatusSymbol::Failed) => {
            Ok(process_status_code_lisp_value(status).unwrap_or_else(|| Value::fixnum(0)))
        }
        Some(ProcessStatusSymbol::Signal) => {
            if proc.kind == ProcessKind::Real {
                Ok(Value::fixnum(process_status_code_value(status)))
            } else {
                Ok(Value::fixnum(0))
            }
        }
        Some(ProcessStatusSymbol::Stop) => {
            if proc.kind == ProcessKind::Real {
                Ok(Value::fixnum(process_status_code_value(status)))
            } else {
                Ok(Value::fixnum(0))
            }
        }
        _ => Ok(Value::fixnum(0)),
    }
}

/// (process-list) -> list of process ids
#[doc(hidden)]
pub(crate) fn builtin_process_list(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_list_impl(&eval.processes(), args)
}

pub(crate) fn builtin_process_list_impl(processes: &ProcessManager, args: &[Value]) -> EvalResult {
    expect_args("process-list", &args, 0)?;
    let ids = processes.list_processes();
    let values: Vec<Value> = ids.iter().map(|id| Value::make_process(*id)).collect();
    Ok(Value::list(values))
}

/// (process-name PROCESS) -> string
#[doc(hidden)]
pub(crate) fn builtin_process_name(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_name_impl(&eval.processes(), args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_name_impl(processes: &ProcessManager, args: &[Value]) -> EvalResult {
    expect_args("process-name", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    match processes.get_any(id) {
        Some(proc) => Ok(proc.name),
        None => Err(signal_wrong_type_processp(args[0])),
    }
}

/// (process-buffer PROCESS) -> buffer or nil
#[doc(hidden)]
pub(crate) fn builtin_process_buffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_buffer_impl(&eval.processes(), args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_buffer_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-buffer", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    match processes.get_any(id) {
        Some(proc) => Ok(proc.buffer),
        None => Err(signal_wrong_type_processp(args[0])),
    }
}

/// (process-coding-system PROCESS) -> (decode . encode)
#[doc(hidden)]
pub(crate) fn builtin_process_coding_system(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_coding_system_impl(&eval.processes(), args)
}

pub(crate) fn builtin_process_coding_system_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-coding-system", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(Value::cons(proc.coding_decode, proc.coding_encode))
}

/// (process-datagram-address PROCESS) -> address-or-nil
#[doc(hidden)]
pub(crate) fn builtin_process_datagram_address(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if args.len() == 1
        && let Some(id) = pending_network_connect_id(&eval.processes(), args[0])?
    {
        eval.wait_while_network_process_connecting(id)?;
    }
    builtin_process_datagram_address_impl(&eval.processes(), args)
}

pub(crate) fn builtin_process_datagram_address_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-datagram-address", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let Some(proc) = processes.get_any(id) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        ));
    };
    if process_has_datagram_semantics(proc) {
        Ok(proc.datagram_address)
    } else {
        Ok(Value::NIL)
    }
}

/// (process-inherit-coding-system-flag PROCESS) -> bool
#[doc(hidden)]
pub(crate) fn builtin_process_inherit_coding_system_flag(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_inherit_coding_system_flag_impl(&eval.processes(), args)
}

pub(crate) fn builtin_process_inherit_coding_system_flag_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-inherit-coding-system-flag", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(Value::bool_val(proc.inherit_coding_system_flag))
}

/// (set-process-buffer PROCESS BUFFER) -> BUFFER
#[doc(hidden)]
pub(crate) fn builtin_set_process_buffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let process = args.first().copied();
    let (processes, mut buffers) = eval.processes_and_buffer_view_mut();
    let result = builtin_set_process_buffer_impl(processes, &mut buffers, args)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(
        &eval.processes(),
        &process.expect("validated arguments"),
    )?;
    eval.setup_process_output_descriptor(id)?;
    Ok(result)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_set_process_buffer_impl(
    processes: &mut ProcessManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
) -> EvalResult {
    expect_args("set-process-buffer", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    // `if (!NILP (buffer)) CHECK_BUFFER (buffer);` (src/process.c:1302-1303),
    // and `CHECK_BUFFER` is `CHECK_TYPE (BUFFERP (x), Qbufferp, x)` and
    // nothing else (src/buffer.h:762-766).  A DEAD buffer is a buffer, and
    // handing one over is how a process legitimately reaches the state
    // `read_and_insert_process_output` (:6464),
    // `internal-default-process-sentinel` (:7969-7971) and
    // `setup_process_coding_systems` (:8395) each guard against.
    match args[1].kind() {
        ValueKind::Nil | ValueKind::Veclike(VecLikeType::Buffer) => {}
        _ => return Err(signal_wrong_type_bufferp(args[1])),
    };
    let proc = processes.get_any_mut(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    if proc.buffer != args[1] {
        proc.buffer = args[1];
        update_process_mark(buffers, proc)?;
    }
    if process_uses_contact_plist(proc) {
        proc.childp =
            process_contact_plist_put(proc.childp, ProcessKeyword::Buffer.value(), args[1])?;
    }
    // GNU reruns coding setup even when BUFFER is the same object.
    proc.coding_state.reset();
    proc.encoding_state = ProcessEncodingState::default();
    Ok(args[1])
}

/// (set-process-coding-system PROCESS &optional DECODING ENCODING) -> nil
#[doc(hidden)]
pub(crate) fn builtin_set_process_coding_system(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let process = args.first().copied();
    let (processes, coding_systems) = eval.processes_and_coding_systems_mut();
    let result =
        builtin_set_process_coding_system_impl(processes, coding_systems, args, symbol_mode)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(
        &eval.processes(),
        &process.expect("validated arguments"),
    )?;
    eval.setup_process_output_descriptor(id)?;
    Ok(result)
}

pub(crate) fn builtin_set_process_coding_system_impl(
    processes: &mut ProcessManager,
    coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_min_args("set-process-coding-system", &args, 1)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("set-process-coding-system"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    // GNU `Fset_process_coding_system` (src/process.c): CHECK_PROCESS first,
    // then DECODING and ENCODING (both defaulting to nil) are validated, then
    // ENCODING (only) is passed through `coding_inherit_eol_type` so a
    // nil/undecided-EOL encode coding normalizes (e.g. nil -> raw-text-unix,
    // utf-8 -> utf-8-unix). DECODING is stored as-is (nil stays nil).
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let decoding = args.get(1).cloned().unwrap_or(Value::NIL);
    let encoding = args.get(2).cloned().unwrap_or(Value::NIL);
    neovm_text::emacs_core::coding::builtin_check_coding_system(coding_systems, &[decoding], mode)?;
    neovm_text::emacs_core::coding::builtin_check_coding_system(coding_systems, &[encoding], mode)?;
    let encoding = neovm_text::emacs_core::coding::coding_inherit_eol_type_unix(
        coding_systems,
        encoding,
        mode,
    );

    let proc = processes.get_any_mut(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    proc.coding_decode = decoding;
    // GNU `set-process-coding-system` ends in `setup_process_coding_systems`
    // (src/process.c:8036), which re-runs `setup_coding_system` -- and that
    // zeroes both `coding->mode` (:5683, so the `CODING_MODE_LAST_BLOCK` latch
    // goes down) and `coding->carryover_bytes` (:5703).
    proc.coding_state.reset();
    proc.encoding_state = ProcessEncodingState::default();
    proc.coding_encode = encoding;
    proc.coding_explicitly_set = true;
    Ok(Value::NIL)
}

/// (set-process-datagram-address PROCESS ADDRESS) -> nil
#[doc(hidden)]
pub(crate) fn builtin_set_process_datagram_address(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if args.len() == 2
        && let Some(id) = pending_network_connect_id(&eval.processes(), args[0])?
    {
        eval.wait_while_network_process_connecting(id)?;
    }
    builtin_set_process_datagram_address_impl(eval.processes_mut(), args)
}

pub(crate) fn builtin_set_process_datagram_address_impl(
    processes: &mut ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("set-process-datagram-address", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let Some(proc) = processes.get_any_mut(id) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        ));
    };
    match proc.live_io().network_socket().map(|s| &**s) {
        Some(NetworkSocket::UdpSocket(socket)) => {
            let Ok(NetworkAddressSpec::Inet(addr)) = parse_network_address_spec(&args[1]) else {
                return Ok(Value::NIL);
            };
            let family_matches = socket
                .local_addr()
                .ok()
                .map(|local_addr| local_addr.is_ipv4() == addr.is_ipv4())
                .or_else(|| {
                    proc.datagram_socket_addr
                        .map(|remote_addr| remote_addr.is_ipv4() == addr.is_ipv4())
                })
                .unwrap_or(true);
            if !family_matches {
                return Ok(Value::NIL);
            }
            proc.datagram_socket_addr = Some(addr);
            proc.datagram_address = socket_addr_to_lisp_value(addr);
            Ok(args[1])
        }
        #[cfg(unix)]
        Some(NetworkSocket::UnixDatagram(_)) => {
            let Ok(NetworkAddressSpec::Local(path)) = parse_network_address_spec(&args[1]) else {
                return Ok(Value::NIL);
            };
            proc.datagram_unix_path = Some(path);
            proc.datagram_address = args[1];
            Ok(args[1])
        }
        _ => Ok(Value::NIL),
    }
}

/// (set-process-inherit-coding-system-flag PROCESS FLAG) -> FLAG
#[doc(hidden)]
pub(crate) fn builtin_set_process_inherit_coding_system_flag(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_set_process_inherit_coding_system_flag_impl(eval.processes_mut(), args)
}

pub(crate) fn builtin_set_process_inherit_coding_system_flag_impl(
    processes: &mut ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("set-process-inherit-coding-system-flag", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any_mut(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    proc.inherit_coding_system_flag = args[1].is_truthy();
    Ok(args[1])
}

/// (set-process-thread PROCESS THREAD) -> thread-or-nil
#[doc(hidden)]
pub(crate) fn builtin_set_process_thread(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (processes, threads) = eval.processes_and_threads();
    let (id, read_lock, value) = builtin_set_process_thread_core(processes, threads, args)?;
    // GNU `set_proc_thread` (`src/process.c:1455-1459`) updates `fd_callback_info`
    // only for live descriptors (`infd >= 0`). Never touch `FdWaitTable` for
    // already-deleted/deactivated process records (R1).
    if eval.processes().get(id).is_some() {
        eval.green_fd_wait_set_process_lock(id, read_lock);
    }
    Ok(value)
}

fn builtin_set_process_thread_core(
    processes: &mut ProcessManager,
    threads: &ThreadManager,
    args: &[Value],
) -> Result<(ProcessId, ProcessReadLock, Value), Flow> {
    expect_args("set-process-thread", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let (value, read_lock) = if args[1].is_nil() {
        (Value::NIL, ProcessReadLock::Unlocked)
    } else if let Some(native) = threads.thread_id_from_handle(&args[1]) {
        (args[1], ProcessReadLock::Thread(native))
    } else {
        return Err(signal_wrong_type_threadp(args[1]));
    };
    let proc = processes.get_any_mut(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    // GNU `Fset_process_thread`: `pset_thread` and `set_proc_thread`
    // (src/process.c:1481-1482).
    proc.thread = value;
    proc.read_lock = read_lock;
    // A read withheld under the old lock goes back to the poller; the next
    // wait the new lock excludes withholds it again if it is still ready.
    if processes.release_withheld_read(id) {
        let accepts_output = processes.get(id).is_some_and(process_filter_accepts_output);
        processes.set_process_output_read_interest(id, accepts_output);
    }
    Ok((id, read_lock, value))
}

/// (set-process-window-size PROCESS HEIGHT WIDTH) -> t-or-nil
#[doc(hidden)]
pub(crate) fn builtin_set_process_window_size(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_set_process_window_size_impl(eval.processes_mut(), args)
}

pub(crate) fn builtin_set_process_window_size_impl(
    processes: &mut ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("set-process-window-size", &args, 3)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let height = expect_ushort_dimension(&args[1])?;
    let width = expect_ushort_dimension(&args[2])?;
    let is_live = processes.get(id).is_some();
    let proc = processes.get_any_mut(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    proc.window_rows = Some(i64::from(height));
    proc.window_cols = Some(i64::from(width));
    if !is_live {
        return Ok(Value::NIL);
    }
    if let Some(pty_master) = proc.live_io().pty_master() {
        let pty_size = portable_pty::PtySize {
            rows: height,
            cols: width,
            pixel_width: 0,
            pixel_height: 0,
        };
        return Ok(Value::bool_val(pty_master.resize(pty_size).is_ok()));
    }
    if proc.kind == ProcessKind::Real && !process_has_subprocess_backing(proc) {
        return Ok(Value::T);
    }
    Ok(Value::NIL)
}

/// (process-menu-visit-buffer LINE) -> nil
/// (process-tty-name PROCESS &optional STREAM) -> string-or-nil
#[doc(hidden)]
pub(crate) fn builtin_process_tty_name(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_tty_name_impl(&eval.processes(), args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_tty_name_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("process-tty-name", &args, 1)?;
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("process-tty-name"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    let stream = args.get(1).cloned().unwrap_or(Value::NIL);
    let tty_value = || proc.tty_name;

    match ProcessTtyStream::from_value(&stream) {
        None if stream.is_nil() => Ok(tty_value()),
        Some(ProcessTtyStream::Stdin) => {
            if proc.tty_stdin {
                Ok(tty_value())
            } else {
                Ok(Value::NIL)
            }
        }
        Some(ProcessTtyStream::Stdout) => {
            if proc.tty_stdout {
                Ok(tty_value())
            } else {
                Ok(Value::NIL)
            }
        }
        Some(ProcessTtyStream::Stderr) => {
            if proc.tty_stderr && proc.stderrproc.is_nil() {
                Ok(tty_value())
            } else {
                Ok(Value::NIL)
            }
        }
        None => Err(signal(
            "error",
            vec![Value::string("Unknown stream"), stream],
        )),
    }
}

/// (process-mark PROCESS) -> marker
#[doc(hidden)]
pub(crate) fn builtin_process_mark(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_mark_impl(&eval.processes(), &eval.edit.buffers, args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_mark_impl(
    processes: &ProcessManager,
    _buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-mark", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(proc.mark)
}

/// (process-type PROCESS) -> symbol
#[doc(hidden)]
pub(crate) fn builtin_process_type(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_type_impl(&eval.processes(), &eval.edit.buffers, args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_type_impl(
    processes: &ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-type", &args, 1)?;
    let id = resolve_get_process_designator_in_state(processes, buffers, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(proc.proc_type)
}

/// (process-thread PROCESS) -> object-or-nil
#[doc(hidden)]
pub(crate) fn builtin_process_thread(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_thread_impl(&eval.processes(), args)
}

pub(crate) fn builtin_process_thread_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-thread", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(proc.thread)
}

/// (process-send-region PROCESS START END) -> nil
#[doc(hidden)]
pub(crate) fn builtin_process_send_region(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("process-send-region", &args, 3)?;

    if let Some(id) = process_value_to_id(&args[0])
        && is_stale_process_id_designator_in_manager(&eval.processes(), &args[0])
    {
        let _ = neovm_edit::emacs_core::position::LispRegionArgs::from_values(
            &eval.edit.buffers,
            args[1],
            args[2],
        )?;
        return Err(signal_process_not_running_in_manager(&eval.processes(), id));
    }

    let id =
        resolve_get_process_designator_in_state(&eval.processes(), &eval.edit.buffers, &args[0])?;
    eval.wait_while_network_process_connecting(id)?;
    // GNU `send_process` (`src/process.c:6722`): wait for pending async TLS
    // negotiation before testing `p->status` or sending.
    eval.wait_for_nonblocking_tls_negotiation(id)?;
    // `process-send-region` reaches GNU's `send_process` too, and therefore
    // the same `update_status` at :6726.
    if eval
        .processes_mut()
        .observe(UpdateStatusSite::SendProcess, id)
        .is_some_and(|observed| !observed.allows_send())
    {
        return Err(signal_process_not_running_in_manager(&eval.processes(), id));
    }
    let region_args = neovm_edit::emacs_core::position::LispRegionArgs::from_values(
        &eval.edit.buffers,
        args[1],
        args[2],
    )?;

    let region_text = {
        let buf = eval
            .edit
            .buffers
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let region = checked_region_bytes(buf, region_args)?;
        buf.buffer_substring_lisp_string_range(region)
    };

    let encoded = encode_process_send_input_in_context(eval, id, region_text)?;
    eval.send_process_input_reentrant(id, &encoded)?;
    Ok(Value::NIL)
}

/// The `ProcessManager`-only spelling of `process-send-region`; `#[cfg(any(test, feature = "test-support"))]`
/// for the reason [`builtin_process_send_string_impl`] gives.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_send_region_impl(
    processes: &mut ProcessManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
) -> EvalResult {
    expect_args("process-send-region", &args, 3)?;

    if let Some(id) = process_value_to_id(&args[0])
        && is_stale_process_id_designator_in_manager(processes, &args[0])
    {
        let _ = neovm_edit::emacs_core::position::LispRegionArgs::from_values(
            &**buffers, args[1], args[2],
        )?;
        return Err(signal_process_not_running_in_manager(processes, id));
    }

    let id = resolve_get_process_designator_in_state(processes, &**buffers, &args[0])?;
    if processes
        .observe(UpdateStatusSite::SendProcess, id)
        .is_some_and(|observed| !observed.allows_send())
    {
        return Err(signal_process_not_running_in_manager(processes, id));
    }
    let region_args = neovm_edit::emacs_core::position::LispRegionArgs::from_values(
        &**buffers, args[1], args[2],
    )?;

    let region_text = {
        let buf = buffers
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let region = checked_region_bytes(buf, region_args)?;
        buf.buffer_substring_lisp_string_range(region)
    };

    // Encode the region text through the process's ENCODE coding system, exactly
    // like `process-send-string` (GNU `send_process`).
    let encoded = encode_process_send_input(
        processes,
        id,
        &region_text,
        neovm_text::emacs_core::coding::EolConversion::Enabled,
    );
    if !processes.send_input(id, &encoded)? {
        return Err(signal("error", vec![Value::string("Process not found")]));
    }
    Ok(Value::NIL)
}

/// (process-send-eof &optional PROCESS) -> process-or-nil
#[doc(hidden)]
pub(crate) fn builtin_process_send_eof(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if args.len() <= 1 {
        let maybe_id = args
            .first()
            .map(|process| {
                resolve_get_process_designator_in_state(
                    &eval.processes(),
                    &eval.edit.buffers,
                    process,
                )
            })
            .unwrap_or_else(|| {
                resolve_optional_process_or_current_buffer_in_state(
                    &eval.processes(),
                    &eval.edit.buffers,
                    None,
                )
            })
            .ok();
        if let Some(id) = maybe_id
            && eval.processes().get(id).is_some_and(|proc| {
                proc.kind == ProcessKind::Network
                    && proc.live_io().pending_network_connect().is_some()
            })
        {
            eval.wait_while_network_process_connecting(id)?;
        }
        if let Some(id) = maybe_id
            && eval.processes().get(id).is_some_and(|proc| proc.tty_stdin)
        {
            if eval
                .processes_mut()
                .observe(UpdateStatusSite::ProcessSendEof, id)
                .is_some_and(|observed| !observed.allows_send())
            {
                return Err(signal_process_not_running_in_manager(&eval.processes(), id));
            }
            if let Some(proc) = eval.processes_mut().get_mut(id) {
                proc.eof_sent_to_process = true;
            }
            // GNU process.c sends an unencoded EOT byte through `send_process'
            // when the child's input is a PTY.  Route it through the same
            // reentrant write queue as ordinary input so EOF is ordered after
            // every byte already accepted by `process-send-string'.
            eval.send_process_input_reentrant(id, &LispString::from_unibyte(vec![0x04]))?;
            return Ok(args.first().copied().unwrap_or(Value::NIL));
        }
    }
    let (processes, buffers) = eval.processes_and_buffer_view_mut();
    builtin_process_send_eof_impl(processes, &buffers, args)
}

/// Send EOF to a non-PTY process. Any poll-registered pipe `stdin` is wrapped
/// in `PollRegistration<File>` and automatically unregisters before closing.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn send_eof_to_process(proc: &mut Process) -> EvalResult {
    // GNU returns a datagram process untouched before both the liveness gate
    // and every EOF state mutation (src/process.c:7444-7445).
    if process_has_datagram_semantics(proc) {
        return Ok(Value::NIL);
    }
    proc.eof_sent_to_process = true;

    // GNU's serial branch only drains the device; it neither closes the
    // writer nor replaces it with /dev/null (src/process.c:7470-7478).
    if proc.kind == ProcessKind::Serial {
        return Ok(Value::NIL);
    }

    // EPIPE already changed GNU's `outfd` to -1. `process-send-eof` still
    // enters the non-PTY/non-serial branch and installs /dev/null, but it does
    // not try to shut down the old descriptor because it is negative. Mirror
    // that semantic state transition without touching the retained readable
    // owner of a bidirectional Rust transport.
    if proc.input_disposition == ProcessInputDisposition::Disconnected {
        proc.input_disposition = ProcessInputDisposition::Discard;
        return Ok(Value::NIL);
    }

    if let Some(tls) = proc.live_io_mut().tls_stream_mut() {
        tls.send_close_notify(false)
            .map(|_| ())
            .map_err(|err| signal_process_io("Sending EOF to process", None, err))?;
        proc.input_disposition = ProcessInputDisposition::Discard;
        return Ok(Value::NIL);
    }

    if let Some(socket) = proc.live_io().network_socket() {
        if let Some(result) = socket.shutdown_write() {
            result.map_err(|err| signal_process_io("Sending EOF to process", None, err))?;
            proc.input_disposition = ProcessInputDisposition::Discard;
        }
        return Ok(Value::NIL);
    }

    let _ = proc.live_io_mut().child_mut().close_stdin();
    // GNU opens the null output device even when there was no old descriptor
    // to close. `Discard` models that sink without allocating an OS fd.
    proc.input_disposition = ProcessInputDisposition::Discard;
    Ok(Value::NIL)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_send_eof_impl(
    processes: &mut ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    if args.len() > 1 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("process-send-eof"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    if let Some(process) = args.first()
        && !process.is_nil()
    {
        if let Some(id) = process_value_to_id(process)
            && is_stale_process_id_designator_in_manager(processes, process)
        {
            return Err(signal_process_not_running_in_manager(processes, id));
        }
        let id = resolve_get_process_designator_in_state(processes, buffers, process)?;
        process_send_eof_liveness_gate(processes, id)?;
        if let Some(proc) = processes.get_mut(id) {
            send_eof_to_process(proc)?;
        }
        return Ok(*process);
    }
    let id = resolve_optional_process_or_current_buffer_in_state(processes, buffers, args.first())?;
    process_send_eof_liveness_gate(processes, id)?;
    if let Some(proc) = processes.get_mut(id) {
        send_eof_to_process(proc)?;
    }
    Ok(Value::NIL)
}

/// GNU `Fprocess_send_eof`'s "Make sure the process is really alive" gate
/// (src/process.c:7451-7455), which this port did not have on the non-pty
/// path at all -- `process-send-eof` answered `ok` for a child that had
/// exited where GNU raises `Process NAME not running: finished`.
///
/// The datagram exemption above it is GNU's own: `Fprocess_send_eof` returns
/// the process untouched for a datagram connection at :7444-7445, BEFORE the
/// gate, so a datagram is never rejected by it.
pub(super) fn process_send_eof_liveness_gate(
    processes: &mut ProcessManager,
    id: ProcessId,
) -> Result<(), Flow> {
    if processes
        .get(id)
        .is_some_and(process_has_datagram_semantics)
    {
        return Ok(());
    }
    if processes
        .observe(UpdateStatusSite::ProcessSendEof, id)
        .is_some_and(|observed| !observed.allows_send())
    {
        return Err(signal_process_not_running_in_manager(processes, id));
    }
    Ok(())
}

/// (process-running-child-p &optional PROCESS) -> bool
#[doc(hidden)]
pub(crate) fn builtin_process_running_child_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_running_child_p_impl(&eval.processes(), &eval.edit.buffers, args)
}

#[cfg(unix)]
pub(super) fn process_tty_foreground_group(proc: &Process) -> Option<i32> {
    // GNU's emacs_get_tty_pgrp probes `p->infd` (src/process.c:7003-7025):
    // the pty master for a pty connection, the shared output pipe for a pipe
    // connection.  The platform answers for a pipe differ and GNU propagates
    // them: Linux's TIOCGPGRP fails with ENOTTY and process-running-child-p
    // returns t, while Darwin's succeeds with process group 0 and GNU returns
    // the fixnum 0.  Probing only a pty master made Neo answer t on both.
    {
        use std::os::fd::AsRawFd;
        let input_fd = proc
            .live_io()
            .pty_master()
            .and_then(|master| master.as_raw_fd())
            .or_else(|| proc.live_io().child_stdout().map(AsRawFd::as_raw_fd));
        if let Some(gid) = input_fd.and_then(sys::fd_foreground_pgrp) {
            return Some(gid);
        }
    }

    // GNU retries through the controlling tty's path when the fd probe fails
    // and the process recorded a tty name.
    let tty_name = proc.tty_name.as_lisp_string()?;
    if tty_name.as_bytes().is_empty() {
        return None;
    }
    let tty_path = lisp_string_to_os_string(tty_name);
    sys::tty_path_foreground_pgrp(tty_path.as_os_str())
}

#[cfg(not(unix))]
pub(super) fn process_tty_foreground_group(_proc: &Process) -> Option<i32> {
    None
}

pub(super) fn process_running_child_value(proc: &Process) -> Value {
    if !process_has_subprocess_backing(proc) {
        return Value::NIL;
    }
    if let Some(gid) = process_tty_foreground_group(proc) {
        if proc.os_pid.is_some_and(|pid| pid as i64 == gid as i64) {
            Value::NIL
        } else {
            Value::fixnum(gid as i64)
        }
    } else {
        Value::T
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_running_child_p_impl(
    processes: &ProcessManager,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    if args.len() > 1 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("process-running-child-p"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    // GNU checks `!EQ (p->type, Qreal)` at src/process.c:7042-7044 BEFORE
    // `p->infd < 0` at :7045-7047, so a pipe answers "is not a subprocess"
    // however long it has been dead.
    if let Some(process) = args.first()
        && let Some(id) = process_value_to_id(process)
        && is_stale_real_process_designator_in_manager(processes, process)
    {
        return Err(signal_process_not_active_in_manager(processes, id));
    }
    let id = resolve_optional_process_or_current_buffer_in_state(processes, buffers, args.first())?;
    let proc = processes
        .get_any(id)
        .ok_or_else(|| signal_process_not_active_in_manager(processes, id))?;
    if proc.kind != ProcessKind::Real {
        return Err(signal_process_not_subprocess(proc));
    }
    if processes.get(id).is_none() {
        return Err(signal_process_not_active_in_manager(processes, id));
    }
    Ok(process_running_child_value(proc))
}

/// (accept-process-output &optional PROCESS SECONDS MILLISECS JUST-THIS-ONE) -> bool
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_accept_process_output(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if let Some(process) = args.first()
        && !process.is_nil()
        && let Some(id) = resolve_live_process_designator_in_manager(eval.processes_mut(), process)
            .or_else(|| {
                is_stale_process_id_designator_in_manager(eval.processes(), process)
                    .then(|| process_value_to_id(process))
                    .flatten()
            })
    {
        signal_if_process_locked_to_other_thread(eval, id)?;
    }
    let Some(request) = parse_accept_process_output_request(eval.processes_mut(), &args)? else {
        return Ok(Value::NIL);
    };

    match eval.wait_for_process_output(request.wait)? {
        ProcessOutputWaitOutcome::ProcessActivity => Ok(Value::T),
        ProcessOutputWaitOutcome::NoProcessActivity => Ok(Value::NIL),
    }
}

/// GNU `Faccept_process_output` (src/process.c:4895-4911): "Can't wait for a
/// process that is dedicated to a different thread."  The test is the
/// Lisp-visible thread slot, checked before the timeout arguments.
fn signal_if_process_locked_to_other_thread(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    id: ProcessId,
) -> Result<(), Flow> {
    let Some(thread) = eval.processes().get_any(id).map(|proc| proc.thread) else {
        return Ok(());
    };
    if thread.is_nil() || thread == current_thread_handle(eval.threads()) {
        return Ok(());
    }
    let process = Value::make_process(id);
    let name = eval.apply(Value::symbol("process-name"), vec![process])?;
    let thread_name = eval.apply(Value::symbol("thread-name"), vec![thread])?;
    let label = if thread_name.is_string() {
        thread_name
    } else {
        eval.apply(Value::symbol("prin1-to-string"), vec![thread, Value::T])?
    };
    let message = eval.apply(
        Value::symbol("format"),
        vec![
            Value::string("Attempt to accept output from process %s locked to thread %s"),
            name,
            label,
        ],
    )?;
    Err(signal(LispCondition::Error, vec![message]))
}

/// (get-process NAME) -> process-or-nil
#[doc(hidden)]
pub(crate) fn builtin_get_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_get_process_impl(&eval.processes(), args)
}

pub(crate) fn builtin_get_process_impl(processes: &ProcessManager, args: &[Value]) -> EvalResult {
    expect_args("get-process", &args, 1)?;
    // GNU `Fget_process`: a process object is returned unchanged; otherwise the
    // argument must be a name string.
    if args[0].is_process() {
        return Ok(args[0]);
    }
    let name = expect_string_strict(&args[0])?;
    match processes.find_by_name(&name) {
        Some(id) => Ok(Value::make_process(id)),
        None => Ok(Value::NIL),
    }
}

/// (get-buffer-process BUFFER-OR-NAME) -> process-or-nil
#[doc(hidden)]
pub(crate) fn builtin_get_buffer_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_get_buffer_process_impl(&eval.edit.buffers, &eval.processes(), args)
}

pub(crate) fn builtin_get_buffer_process_impl(
    buffers: &BufferManager,
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("get-buffer-process", &args, 1)?;
    let Some(buffer_id) = resolve_buffer_for_process_lookup_in_state(buffers, &args[0])? else {
        return Ok(Value::NIL);
    };
    match processes.find_by_buffer_id(buffer_id) {
        Some(id) => Ok(Value::make_process(id)),
        None => Ok(Value::NIL),
    }
}

/// (processp OBJECT) -> bool
#[doc(hidden)]
pub(crate) fn builtin_processp(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_processp_impl(&eval.processes(), args)
}

pub(crate) fn builtin_processp_impl(_processes: &ProcessManager, args: &[Value]) -> EvalResult {
    expect_args("processp", &args, 1)?;
    // GNU `Fprocessp` is purely structural: any process object is `t`, even
    // after it has exited (it stays a process object).  A bare integer is not a
    // process.
    Ok(Value::bool_val(args[0].is_process()))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_live_p_impl(
    processes: &mut ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-live-p", &args, 1)?;
    let Some(id) = process_value_to_id(&args[0]).and_then(|id| processes.get(id).map(|_| id))
    else {
        return Ok(Value::NIL);
    };
    // Keep this a recorded-state query, like GNU's process predicates.  Wait
    // paths observe child exits and update `status`; `process-live-p` must not
    // perform a fresh no-wait child probe on its own.
    let proc = processes.get(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(process_live_status_value(proc))
}

/// (process-id PROCESS) -> integer
#[doc(hidden)]
pub(crate) fn builtin_process_id(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_id_impl(&eval.processes(), args)
}

pub(crate) fn builtin_process_id_impl(processes: &ProcessManager, args: &[Value]) -> EvalResult {
    expect_args("process-id", &args, 1)?;
    // GNU `Fprocess_id` uses CHECK_PROCESS — it requires a genuine process
    // object (no name-string designator), so resolve structurally only.
    let id = process_value_to_id(&args[0])
        .filter(|id| processes.get_any(*id).is_some())
        .ok_or_else(|| signal_wrong_type_processp(args[0]))?;
    let proc = processes
        .get_any(id)
        .ok_or_else(|| signal_wrong_type_processp(args[0]))?;
    // GNU `Fprocess_id` returns the child's real OS pid as an integer
    // (`XPROCESS (process)->pid`), or nil when there is none (pid == 0), as
    // for network/serial/pipe connections.  The internal `ProcessId` used to
    // key the manager is kept separate and never exposed here.
    match proc.os_pid {
        Some(pid) => Ok(Value::fixnum(i64::from(pid))),
        None => Ok(Value::NIL),
    }
}

/// (process-query-on-exit-flag PROCESS) -> bool
#[doc(hidden)]
pub(crate) fn builtin_process_query_on_exit_flag(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_query_on_exit_flag_impl(&eval.processes(), args)
}

pub(crate) fn builtin_process_query_on_exit_flag_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-query-on-exit-flag", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(Value::bool_val(proc.exit_query_policy.queries_on_exit()))
}

/// (set-process-query-on-exit-flag PROCESS FLAG) -> FLAG
#[doc(hidden)]
pub(crate) fn builtin_set_process_query_on_exit_flag(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_set_process_query_on_exit_flag_impl(eval.processes_mut(), args)
}

pub(crate) fn builtin_set_process_query_on_exit_flag_impl(
    processes: &mut ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("set-process-query-on-exit-flag", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let policy = ExitQueryPolicy::from_lisp_query_flag(args[1]);
    let proc = processes.get_any_mut(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    proc.exit_query_policy = policy;
    Ok(args[1])
}

/// (process-command PROCESS) -> list
#[doc(hidden)]
pub(crate) fn builtin_process_command(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_command_impl(&eval.processes(), args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_command_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-command", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(proc.command)
}

/// (process-contact PROCESS &optional KEY NO-BLOCK) -> value
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_process_contact(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if (1..=3).contains(&args.len()) {
        let no_block = args.get(2).is_some_and(|value| value.is_truthy());
        if let Some(id) = pending_network_connect_id(&eval.processes(), args[0])? {
            if no_block {
                return Ok(Value::NIL);
            }
            eval.wait_while_network_process_connecting(id)?;
        }
    }
    builtin_process_contact_impl(&eval.processes(), args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_contact_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("process-contact", &args, 1)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("process-contact"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    let key = args.get(1).copied().unwrap_or(Value::NIL);
    let mut contact = proc.childp;
    match proc.proc_type.as_bare_symbol_name() {
        Some("network") => {
            if process_is_datagram_network(proc)
                && (key == Value::T || key == ProcessKeyword::Remote.value())
            {
                contact = process_contact_plist_put(
                    contact,
                    ProcessKeyword::Remote.value(),
                    proc.datagram_address,
                )?;
            }
            if key == Value::T {
                Ok(contact)
            } else if key.is_nil() {
                Ok(Value::list(vec![
                    process_contact_plist_get(contact, ProcessKeyword::Host.value()),
                    process_contact_plist_get(contact, ProcessKeyword::Service.value()),
                ]))
            } else {
                Ok(process_contact_plist_get(contact, key))
            }
        }
        Some("serial") => {
            if key == Value::T {
                Ok(contact)
            } else if key.is_nil() {
                Ok(Value::list(vec![
                    process_contact_plist_get(contact, ProcessKeyword::Port.value()),
                    process_contact_plist_get(contact, ProcessKeyword::Speed.value()),
                ]))
            } else {
                Ok(process_contact_plist_get(contact, key))
            }
        }
        Some("pipe") => {
            if key == Value::T {
                Ok(contact)
            } else if key.is_nil() {
                Ok(Value::T)
            } else {
                Ok(process_contact_plist_get(contact, key))
            }
        }
        _ => Ok(contact),
    }
}

/// (process-filter PROCESS) -> function
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_process_filter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_filter_impl(&eval.processes(), args)
}

pub(crate) fn builtin_process_filter_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-filter", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(proc.filter)
}

/// (set-process-filter PROCESS FILTER) -> FILTER
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_set_process_filter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let process = args.first().copied();
    let result = builtin_set_process_filter_impl(eval.processes_mut(), args)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(
        &eval.processes(),
        &process.expect("validated arguments"),
    )?;
    eval.setup_process_output_descriptor(id)?;
    Ok(result)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_set_process_filter_impl(
    processes: &mut ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("set-process-filter", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let stored = if args[1].is_nil() {
        Value::symbol(DEFAULT_PROCESS_FILTER_SYMBOL)
    } else {
        args[1]
    };
    let (accepted_output_before, accepts_output_after) = {
        let proc = processes.get_any_mut(id).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("processp"), args[0]],
            )
        })?;
        let accepted_output_before = process_filter_accepts_output(proc);
        proc.filter = stored;
        // Like set-process-buffer, GNU reruns setup on same-filter assignments.
        proc.coding_state.reset();
        proc.encoding_state = ProcessEncodingState::default();
        if process_uses_contact_plist(proc) {
            proc.childp =
                process_contact_plist_put(proc.childp, ProcessKeyword::Filter.value(), stored)?;
        }
        (accepted_output_before, process_filter_accepts_output(proc))
    };
    if accepted_output_before != accepts_output_after {
        processes.set_process_output_read_interest(id, accepts_output_after);
    }
    Ok(stored)
}

/// (process-sentinel PROCESS) -> function
#[doc(hidden)]
pub(crate) fn builtin_process_sentinel(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_sentinel_impl(&eval.processes(), args)
}

pub(crate) fn builtin_process_sentinel_impl(
    processes: &ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("process-sentinel", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(proc.sentinel)
}

/// (set-process-sentinel PROCESS SENTINEL) -> SENTINEL
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_set_process_sentinel(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_set_process_sentinel_impl(eval.processes_mut(), args)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_set_process_sentinel_impl(
    processes: &mut ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("set-process-sentinel", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let stored = if args[1].is_nil() {
        Value::symbol(DEFAULT_PROCESS_SENTINEL_SYMBOL)
    } else {
        args[1]
    };
    let proc = processes.get_any_mut(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    proc.sentinel = stored;
    if process_uses_contact_plist(proc) {
        proc.childp =
            process_contact_plist_put(proc.childp, ProcessKeyword::Sentinel.value(), stored)?;
    }
    Ok(stored)
}

/// (process-plist PROCESS) -> plist
#[doc(hidden)]
pub(crate) fn builtin_process_plist(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_process_plist_impl(&eval.processes(), args)
}

pub(crate) fn builtin_process_plist_impl(processes: &ProcessManager, args: &[Value]) -> EvalResult {
    expect_args("process-plist", &args, 1)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    let proc = processes.get_any(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    Ok(proc.plist)
}

/// (set-process-plist PROCESS PLIST) -> plist
#[doc(hidden)]
pub(crate) fn builtin_set_process_plist(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_set_process_plist_impl(eval.processes_mut(), args)
}

pub(crate) fn builtin_set_process_plist_impl(
    processes: &mut ProcessManager,
    args: &[Value],
) -> EvalResult {
    expect_args("set-process-plist", &args, 2)?;
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &args[0])?;
    if !args[1].is_list() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), args[1]],
        ));
    }
    let proc = processes.get_any_mut(id).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("processp"), args[0]],
        )
    })?;
    proc.plist = args[1];
    Ok(proc.plist)
}

// ---------------------------------------------------------------------------
// Builtins (pure — no evaluator needed)
// ---------------------------------------------------------------------------

/// (getenv-internal VARIABLE &optional ENV) -> string or nil
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_getenv_internal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("getenv-internal", &args, 1)?;
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("getenv-internal"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    // `getenv_internal` takes `&mut Context`, so a borrow of VARNAME's payload
    // would span it. The name is short and this is not a hot path, so copy the
    // bytes out rather than reason about whether the callee can reach a
    // safepoint (DIVERGENCES.md 163).
    let varname = eval.expect_lisp_string(args[0])?.clone();
    super::super::environment::getenv_internal(
        eval,
        &varname,
        args.get(1).copied().unwrap_or(Value::NIL),
    )
}

/// (set-binary-mode STREAM MODE) -> t
///
/// Batch/runtime compatibility path. Accepts stdin/stdout/stderr symbols.
#[doc(hidden)]
pub(crate) fn builtin_set_binary_mode(args: &[Value]) -> EvalResult {
    expect_args("set-binary-mode", &args, 2)?;
    let stream = args[0].as_bare_symbol_name().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        )
    })?;

    match stream {
        "stdin" | "stdout" | "stderr" => Ok(Value::T),
        _ => Err(signal(
            "error",
            vec![Value::string("unsupported stream"), args[0]],
        )),
    }
}
