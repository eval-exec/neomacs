//! Platform abstraction for network socket options, readiness polling, and
//! Unix-domain socket creation.

use neovm_eval::emacs_core::eval::data::process_state::NetworkSocketOptionSpec;
use neovm_value::error::EvalResult;
use socket2::Socket;

std::cfg_select! {
    unix => {
        mod unix;
        pub(in crate::emacs_core::process) use self::unix::{
            bind_unix_datagram_socket, bind_unix_listener_socket,
            bind_unix_seqpacket_listener_socket, start_nonblocking_unix_stream_socket,
            unbound_unix_datagram_socket,
        };
        pub(super) use self::unix::{
            listener_ready_for_accept, network_datagram_poll_ready, network_read_init_len,
            process_pending_connect_ready_for_poll, sock_ref_for_network_socket,
            socket_is_datagram, try_read_network_stream_fast_path,
        };
    }
    _ => {
        mod non_unix;
        pub(super) use self::non_unix::{
            listener_ready_for_accept, network_datagram_poll_ready, network_read_init_len,
            process_pending_connect_ready_for_poll, sock_ref_for_network_socket,
            socket_is_datagram, try_read_network_stream_fast_path,
        };
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn signal_bad_network_option_value(
    keyword: neovm_eval::emacs_core::eval::data::process_state::ProcessKeyword,
) -> neovm_value::error::Flow {
    neovm_value::error::signal(
        "error",
        vec![neovm_value::value::Value::string(format!(
            "Bad option value for {}",
            keyword.keyword()
        ))],
    )
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn network_option_i32_value(
    keyword: neovm_eval::emacs_core::eval::data::process_state::ProcessKeyword,
    value: neovm_value::value::Value,
) -> Result<i32, neovm_value::error::Flow> {
    match value.as_fixnum().and_then(|n| i32::try_from(n).ok()) {
        Some(n) => Ok(n),
        None => Err(signal_bad_network_option_value(keyword)),
    }
}

pub(super) fn apply_network_socket_option_to_socket(
    socket: &Socket,
    spec: NetworkSocketOptionSpec,
) -> EvalResult {
    std::cfg_select! {
        any(unix, windows) => {
            use neovm_eval::emacs_core::eval::data::process_state::NetworkSocketOption;
            use neovm_value::value::Value;

            let value = spec.value;
            let result = match spec.option {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                NetworkSocketOption::Bindtodevice => {
                    if value.is_nil() {
                        socket.bind_device(None)
                    } else if let Some(name) = value.as_lisp_string() {
                        socket.bind_device(Some(name.as_bytes()))
                    } else {
                        return Err(signal_bad_network_option_value(spec.keyword));
                    }
                }
                NetworkSocketOption::Broadcast => socket.set_broadcast(value.is_truthy()),
                NetworkSocketOption::Dontroute => {
                    super::super::sys::set_socket_dontroute(socket, value.is_truthy())
                }
                NetworkSocketOption::Keepalive => socket.set_keepalive(value.is_truthy()),
                NetworkSocketOption::Linger => {
                    let onoff = !value.is_nil();
                    let linger = value
                        .as_fixnum()
                        .and_then(|n| i32::try_from(n).ok())
                        .unwrap_or(0);
                    super::super::sys::set_socket_linger(socket, onoff, linger)
                }
                NetworkSocketOption::Oobinline => socket.set_out_of_band_inline(value.is_truthy()),
                #[cfg(any(target_os = "linux", target_os = "android"))]
                NetworkSocketOption::Priority => {
                    use std::os::fd::AsRawFd;
                    let priority = network_option_i32_value(spec.keyword, value)?;
                    super::super::sys::set_socket_priority(socket.as_raw_fd(), priority)
                }
                NetworkSocketOption::Reuseaddr => socket.set_reuse_address(value.is_truthy()),
                NetworkSocketOption::Nodelay => socket.set_tcp_nodelay(value.is_truthy()),
            };

            result
                .map(|_| Value::T)
                .map_err(|err| super::signal_network_option_io_error(spec.keyword, value, err))
        }
        _ => {
            let _ = socket;
            Err(neovm_value::error::signal(
                "error",
                vec![neovm_value::value::Value::string(format!(
                    "Unsupported network option {}",
                    spec.keyword.keyword()
                ))],
            ))
        }
    }
}
