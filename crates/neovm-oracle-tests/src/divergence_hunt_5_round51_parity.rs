//! GNU Emacs 31.1 parity for runtime divergences, round 51.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

#[cfg(target_os = "linux")]
use std::{
    io::Read,
    os::fd::AsRawFd,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::common::assert_oracle_parity_expect;
#[cfg(target_os = "linux")]
use crate::common::assert_oracle_parity_with_env_expect;

/// Private bus supplied as `DBUS_SYSTEM_BUS_ADDRESS` for the system-bus
/// success case.  On this attested oracle a private bus still makes GNU
/// return the connection counter 2, while NEO Emacs returns 1.
#[cfg(target_os = "linux")]
struct PrivateBus {
    child: Child,
    address: String,
}

#[cfg(target_os = "linux")]
impl PrivateBus {
    fn start() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock is after the Unix epoch")
            .as_nanos();
        let child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .arg(format!(
                "--address=unix:abstract=neomacs-hunt-system-{}-{nonce}",
                std::process::id()
            ))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("private dbus-daemon is required");
        // Own the child before any later step can panic.  Dropping a bare
        // `Child` does not terminate the daemon.
        let mut bus = Self {
            child,
            address: String::new(),
        };
        let mut stdout = bus
            .child
            .stdout
            .take()
            .expect("dbus-daemon stdout is piped");
        let fd = stdout.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert!(flags >= 0, "read dbus-daemon stdout flags");
        let set = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
        assert!(set >= 0, "make dbus-daemon stdout nonblocking");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut published = Vec::new();
        let address = loop {
            let mut chunk = [0u8; 256];
            match stdout.read(&mut chunk) {
                Ok(0) => {}
                Ok(n) => published.extend_from_slice(&chunk[..n]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("read private D-Bus address: {error}"),
            }
            if published.contains(&b'\n') {
                break String::from_utf8(published)
                    .expect("private D-Bus address is UTF-8")
                    .trim()
                    .to_owned();
            }
            if bus.child.try_wait().expect("dbus-daemon status").is_some()
                || Instant::now() >= deadline
            {
                panic!("private D-Bus daemon did not publish its address");
            }
            thread::sleep(Duration::from_millis(10));
        };
        assert!(
            address.starts_with("unix:abstract="),
            "private bus address: {address}"
        );
        bus.address = address;
        bus
    }
}

#[cfg(target_os = "linux")]
impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// GNU `Fset_mouse_pixel_position` (`src/frame.c:3457-3469`) requires
/// FRAME to be a live frame.  `CHECK_LIVE_FRAME` signals `frame-live-p`
/// for nil.
#[test]
fn oracle_set_mouse_pixel_position_nil_signals_frame_live_p() {
    let form = r#"(condition-case err
    (set-mouse-pixel-position nil 0 0)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus__init_bus` (`src/dbusbind.c:1206-1211`) validates BUS with
/// `XD_DBUS_VALIDATE_BUS_ADDRESS`.  A symbol other than the known bus
/// keywords signals `dbus-error` `"Wrong bus name"` and includes that
/// symbol (`src/dbusbind.c:305-311`).
#[test]
fn oracle_dbus_init_bus_t_signals_wrong_bus_name() {
    let form = r#"(condition-case err
    (dbus--init-bus t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"Wrong bus name\" t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus__init_bus` (`src/dbusbind.c:1288-1292`) returns the D-Bus
/// connection reference counter.  A private bus supplied as
/// `DBUS_SYSTEM_BUS_ADDRESS` makes that counter 2.
#[cfg(target_os = "linux")]
#[test]
fn oracle_dbus_init_bus_system_returns_two() {
    let bus = PrivateBus::start();
    let form = r#"(condition-case err
    (dbus--init-bus :system)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_with_env_expect(
        form,
        &[("DBUS_SYSTEM_BUS_ADDRESS", bus.address.as_str())],
        expect,
    );
}

/// GNU `Funencodable_char_position` (`src/coding.c:9245-9249`) validates
/// the buffer region before it inspects COUNT.  START 0 is outside the
/// current buffer, so GNU signals `args-out-of-range`.
#[test]
fn oracle_unencodable_char_position_zero_signals_args_out_of_range() {
    let form = r#"(condition-case err
    (unencodable-char-position 0 3 'ascii "abc")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (args-out-of-range #<buffer *scratch*> 0 3)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `check_x_display_info` (`src/xfns.c:176-185`) errors when the
/// selected frame is not an X frame and no X display is open.  Batch
/// `-Q` therefore signals `"X windows are not in use or not initialized"`.
#[test]
fn oracle_x_create_frame_nil_signals_x_windows_not_in_use() {
    let form = r#"(condition-case err
    (x-create-frame nil)
  (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"X windows are not in use or not initialized\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4151`) always stores
/// `unsplittable` from `FRAME_NO_SPLIT_P`.  A batch tty frame therefore
/// includes `(unsplittable)`.
#[test]
fn oracle_frame_parameters_include_unsplittable() {
    let form = r#"(condition-case err
    (assq 'unsplittable (frame-parameters))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (unsplittable)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_print_frames_dialog` (`src/xfns.c:10014-10020`) wraps a
/// non-cons FRAMES argument and then calls `decode_window_system_frame`.
/// Batch `-Q` therefore signals `"Window system frame should be used"`.
#[test]
fn oracle_x_print_frames_dialog_requires_window_system_frame() {
    let form = r#"(condition-case err
    (x-print-frames-dialog)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}
