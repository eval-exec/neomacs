//! #951: GUI clipboard/selection own-verbatim vs foreign-EOL parity across X11
//! and Wayland.
//!
//! GNU Emacs 31.1 contract (`a360712c9d`, attested on `linux-gtk3` X11 oracle):
//! - Own selections are served locally and verbatim (`x_get_local_selection`
//!   `src/xselect.c:2637-2645`, `pgtk_get_local_selection`
//!   `src/pgtkselect.c:1644`): no `foreign-selection` tag, no EOL rewriting.
//!   `gui-selection-value` (`lisp/select.el:153-162, 252-276`) sees our own
//!   CRLF kill unchanged, returns `nil`, and leaves `(car kill-ring)` and its
//!   `yank-handler` text property untouched.
//! - Foreign 8-bit selections are returned as raw unibyte bytes tagged
//!   `foreign-selection` (`src/xselect.c:2150-2178`, `src/pgtkselect.c:1270-1293`)
//!   and decoded in Lisp (`lisp/select.el:384-415` -> `src/coding.c:6761-6815,
//!   7480`): uniform CRLF becomes LF, uniform lone CR becomes LF, and mixed-EOL
//!   text is preserved verbatim; `inhibit-eol-conversion` and
//!   `selection-coding-system` are honoured.
//!
//! Note on coverage roles:
//! - The Wayland row reproduces #951 directly (previously `smithay-clipboard`
//!   and `TextMime::decode` rewrote CR->LF on every read, breaking own CRLF
//!   kills and mixed-EOL foreign pastes).
//! - The X11 foreign-EOL oracle row compares foreign uniform-CRLF, lone-CR,
//!   mixed-EOL, non-ASCII UTF-8+CRLF, and own uniform-CRLF against attested
//!   GNU Emacs 31.1.
#![cfg(target_os = "linux")]
#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, HangCap,
    ProcessGuiCommandRunner,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    ffi::{CStr, CString, c_int, c_long, c_uchar, c_ulong},
    fs,
    io::{ErrorKind, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::{fs::PermissionsExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    event_created_child,
    globals::{BindError, GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
        wl_data_source, wl_keyboard, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1,
    ext_data_control_source_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1, zwlr_data_control_manager_v1, zwlr_data_control_offer_v1,
    zwlr_data_control_source_v1,
};
use x11_dl::xlib;

const MIXED_FILE_BYTES: &[u8] = b"#include <stdlib.h>\r\n#include <stdio.h>\nother contents...\r\n";
const KILLED_LINE_BYTES: &[u8] = b"#include <stdlib.h>\r\n";
const EXTERNAL_MIXED_BYTES: &[u8] = b"A\rB\n\rC\r\n\r\nD";
const UNIFORM_CRLF_BYTES: &[u8] = b"a\r\nb\r\n";
const UNIFORM_CR_BYTES: &[u8] = b"a\rb";
const UTF8_CRLF_BYTES: &[u8] = "héllo\r\nworld\r\n".as_bytes();

fn expected_elisp_byte_list(bytes: &[u8]) -> String {
    let nums: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
    format!("({})", nums.join(" "))
}

fn expected_elisp_char_list(text: &str) -> String {
    let nums: Vec<String> = text.chars().map(|c| (c as u32).to_string()).collect();
    format!("({})", nums.join(" "))
}

fn neo_binary(root: &Path) -> PathBuf {
    neomacs_test_env::neomacs_binary_path(root)
}

fn write_mixed_eol_file(dir: &Path) -> PathBuf {
    let path = dir.join("crlf-yank.txt");
    fs::write(&path, MIXED_FILE_BYTES).expect("write mixed-EOL fixture file");
    path
}

struct ProbeEnv<'a> {
    mode: &'a str,
    probe_file: Option<&'a Path>,
    expect_external_read: bool,
    publish_ready: Option<&'a Path>,
    publish_done: Option<&'a Path>,
}

fn run_probe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    session_env: &[(String, String)],
    binary: PathBuf,
    probe_env: &ProbeEnv<'_>,
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/clipboard-crlf-probe.el");
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("clipboard-crlf-probe", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("NEOMACS_CLIPBOARD_PROBE_MODE", probe_env.mode)
    .with_env("RUST_LOG", "warn")
    .with_env("GSETTINGS_BACKEND", "memory");
    if let Some(probe_file) = probe_env.probe_file {
        plan = plan.with_env(
            "NEOMACS_CLIPBOARD_PROBE_FILE",
            probe_file.to_string_lossy().into_owned(),
        );
    }
    if probe_env.expect_external_read {
        plan = plan.with_env("NEOMACS_CLIPBOARD_EXPECT_EXTERNAL_READ", "1");
    }
    if let Some(ready) = probe_env.publish_ready {
        plan = plan.with_env(
            "NEOMACS_CLIPBOARD_PUBLISH_READY",
            ready.to_string_lossy().into_owned(),
        );
    }
    if let Some(done) = probe_env.publish_done {
        plan = plan.with_env(
            "NEOMACS_CLIPBOARD_PUBLISH_DONE",
            done.to_string_lossy().into_owned(),
        );
    }
    match backend {
        GuiBackend::LinuxX11 => {
            plan = plan
                .with_env("WINIT_UNIX_BACKEND", "x11")
                .with_env("GDK_BACKEND", "x11");
        }
        GuiBackend::LinuxWayland => {
            plan = plan.with_env("WINIT_UNIX_BACKEND", "wayland");
        }
        _ => unreachable!(),
    }
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("CLIPBOARD-CRLF-PASS"), "{context}");
    output
        .lines()
        .filter(|line| line.starts_with("CLIPBOARD-951 "))
        .map(str::to_owned)
        .collect()
}

fn find_record<'a>(records: &'a [String], prefix: &str) -> &'a str {
    records
        .iter()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("missing {prefix} in {records:#?}"))
}

fn assert_expected_crlf_records(records: &[String], expect_external_read: bool) {
    let mut expected_after_yank = Vec::new();
    expected_after_yank.extend_from_slice(&MIXED_FILE_BYTES[..11]);
    expected_after_yank.extend_from_slice(KILLED_LINE_BYTES);
    expected_after_yank.extend_from_slice(&MIXED_FILE_BYTES[11..]);

    if expect_external_read {
        assert_eq!(
            find_record(records, "CLIPBOARD-951 EXTERNAL-READ "),
            format!(
                "CLIPBOARD-951 EXTERNAL-READ {}",
                expected_elisp_byte_list(EXTERNAL_MIXED_BYTES)
            ),
            "mixed-EOL external clipboard read must preserve CR verbatim: {records:#?}"
        );
    }
    assert_eq!(
        find_record(records, "CLIPBOARD-951 BEFORE-BYTES "),
        format!(
            "CLIPBOARD-951 BEFORE-BYTES {}",
            expected_elisp_byte_list(MIXED_FILE_BYTES)
        ),
        "{records:#?}"
    );
    assert_eq!(
        find_record(records, "CLIPBOARD-951 AFTER-YANK "),
        format!(
            "CLIPBOARD-951 AFTER-YANK {}",
            expected_elisp_byte_list(&expected_after_yank)
        ),
        "yanked CRLF line must keep its literal CR byte: {records:#?}"
    );
    assert_eq!(
        find_record(records, "CLIPBOARD-951 KILL-RING-ENTRY "),
        format!(
            "CLIPBOARD-951 KILL-RING-ENTRY {}",
            expected_elisp_byte_list(KILLED_LINE_BYTES)
        ),
        "yank must not overwrite (car kill-ring) with a CR-stripped copy: {records:#?}"
    );
    assert_eq!(
        find_record(records, "CLIPBOARD-951 YANK-HANDLER-SURVIVED "),
        "CLIPBOARD-951 YANK-HANDLER-SURVIVED t",
        "yank-handler text property on (car kill-ring) must survive yank: {records:#?}"
    );
    assert_eq!(
        find_record(records, "CLIPBOARD-951 GUI-SELECTION-VALUE "),
        "CLIPBOARD-951 GUI-SELECTION-VALUE nil",
        "self-paste must return nil from gui-selection-value: {records:#?}"
    );
    assert_eq!(
        find_record(records, "CLIPBOARD-951 MIXED-ROUNDTRIP "),
        format!(
            "CLIPBOARD-951 MIXED-ROUNDTRIP {}",
            expected_elisp_byte_list(EXTERNAL_MIXED_BYTES)
        ),
        "own mixed CR/CRLF clipboard round trip must preserve every byte: {records:#?}"
    );
    assert_eq!(
        find_record(records, "CLIPBOARD-951 OWN-CRLF "),
        format!(
            "CLIPBOARD-951 OWN-CRLF {}",
            expected_elisp_byte_list(UNIFORM_CRLF_BYTES)
        ),
        "own uniform-CRLF clipboard round trip must stay verbatim: {records:#?}"
    );
}

fn assert_expected_foreign_eol_records(
    records: &[String],
    label: &str,
    expected_decoded: &str,
    expected_raw: &str,
) {
    let decoded_list = expected_elisp_char_list(expected_decoded);
    let raw_list = expected_elisp_char_list(expected_raw);
    assert_eq!(
        find_record(records, "CLIPBOARD-951 FOREIGN-UTF8 "),
        format!("CLIPBOARD-951 FOREIGN-UTF8 {decoded_list}"),
        "{label}: gui-get-selection UTF8_STRING must follow GNU decode_eol: {records:#?}"
    );
    assert_eq!(
        find_record(records, "CLIPBOARD-951 FOREIGN-SELVAL "),
        format!("CLIPBOARD-951 FOREIGN-SELVAL {decoded_list}"),
        "{label}: gui-selection-value must follow GNU decode_eol: {records:#?}"
    );
    assert_eq!(
        find_record(records, "CLIPBOARD-951 FOREIGN-INHIBIT-EOL "),
        format!("CLIPBOARD-951 FOREIGN-INHIBIT-EOL {raw_list}"),
        "{label}: inhibit-eol-conversion must keep raw EOL bytes: {records:#?}"
    );
    assert_eq!(
        find_record(records, "CLIPBOARD-951 FOREIGN-UNIX-CS "),
        format!("CLIPBOARD-951 FOREIGN-UNIX-CS {raw_list}"),
        "{label}: selection-coding-system utf-8-unix must keep raw EOL bytes: {records:#?}"
    );
    assert_eq!(
        find_record(records, "CLIPBOARD-951 OWN-CRLF "),
        format!(
            "CLIPBOARD-951 OWN-CRLF {}",
            expected_elisp_byte_list(UNIFORM_CRLF_BYTES)
        ),
        "{label}: own uniform-CRLF selection must stay verbatim: {records:#?}"
    );
}

// ---------------------------------------------------------------------------
// Minimal external X11 CLIPBOARD owner & reader using x11-dl (no xclip needed)
// ---------------------------------------------------------------------------

struct X11ExternalOwner {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl X11ExternalOwner {
    fn start(display_name: &str, payload: &'static [u8]) -> Self {
        let display_c = CString::new(display_name).expect("valid DISPLAY");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

        let join = thread::spawn(move || {
            let xlib = match xlib::Xlib::open() {
                Ok(lib) => lib,
                Err(err) => {
                    let _ = ready_tx.send(Err(format!("Xlib::open: {err}")));
                    return;
                }
            };
            // SAFETY: Xlib calls operate on a thread-private Display opened and
            // closed within this worker thread.
            unsafe {
                let dpy = (xlib.XOpenDisplay)(display_c.as_ptr());
                if dpy.is_null() {
                    let _ = ready_tx.send(Err("XOpenDisplay returned null".to_owned()));
                    return;
                }
                let root = (xlib.XDefaultRootWindow)(dpy);
                let win = (xlib.XCreateSimpleWindow)(dpy, root, 0, 0, 1, 1, 0, 0, 0);
                let atom = |name: &CStr| (xlib.XInternAtom)(dpy, name.as_ptr(), 0);
                let clipboard = atom(c"CLIPBOARD");
                let targets = atom(c"TARGETS");
                let utf8_string = atom(c"UTF8_STRING");
                let text_plain_utf8 = atom(c"text/plain;charset=utf-8");
                let xa_atom = atom(c"ATOM");

                (xlib.XSetSelectionOwner)(dpy, clipboard, win, xlib::CurrentTime);
                (xlib.XFlush)(dpy);
                let owner = (xlib.XGetSelectionOwner)(dpy, clipboard);
                if owner != win {
                    (xlib.XDestroyWindow)(dpy, win);
                    (xlib.XCloseDisplay)(dpy);
                    let _ = ready_tx.send(Err("failed to acquire X11 CLIPBOARD".to_owned()));
                    return;
                }
                let _ = ready_tx.send(Ok(()));

                let conn_fd = (xlib.XConnectionNumber)(dpy);
                let timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: 50_000_000,
                };
                while !stop_thread.load(Ordering::Relaxed) {
                    while (xlib.XPending)(dpy) > 0 {
                        let mut ev: xlib::XEvent = std::mem::zeroed();
                        (xlib.XNextEvent)(dpy, &mut ev);
                        match ev.get_type() {
                            xlib::SelectionClear => {
                                stop_thread.store(true, Ordering::Relaxed);
                                break;
                            }
                            xlib::SelectionRequest => {
                                let req = ev.selection_request;
                                let mut prop = req.property;
                                if prop == 0 {
                                    prop = req.target;
                                }
                                if req.target == targets {
                                    let supported: [c_ulong; 3] =
                                        [targets, utf8_string, text_plain_utf8];
                                    (xlib.XChangeProperty)(
                                        dpy,
                                        req.requestor,
                                        prop,
                                        xa_atom,
                                        32,
                                        xlib::PropModeReplace,
                                        supported.as_ptr().cast::<c_uchar>(),
                                        supported.len() as c_int,
                                    );
                                } else if req.target == utf8_string || req.target == text_plain_utf8
                                {
                                    (xlib.XChangeProperty)(
                                        dpy,
                                        req.requestor,
                                        prop,
                                        req.target,
                                        8,
                                        xlib::PropModeReplace,
                                        payload.as_ptr(),
                                        payload.len() as c_int,
                                    );
                                } else {
                                    prop = 0;
                                }
                                let mut notify = xlib::XEvent {
                                    selection: xlib::XSelectionEvent {
                                        type_: xlib::SelectionNotify,
                                        serial: 0,
                                        send_event: 1,
                                        display: req.display,
                                        requestor: req.requestor,
                                        selection: req.selection,
                                        target: req.target,
                                        property: prop,
                                        time: req.time,
                                    },
                                };
                                (xlib.XSendEvent)(dpy, req.requestor, 0, 0, &mut notify);
                                (xlib.XFlush)(dpy);
                            }
                            _ => {}
                        }
                    }
                    let borrowed = BorrowedFd::borrow_raw(conn_fd);
                    let mut fds = [PollFd::new(&borrowed, PollFlags::IN)];
                    let _ = poll(&mut fds, Some(&timeout));
                }
                (xlib.XDestroyWindow)(dpy, win);
                (xlib.XCloseDisplay)(dpy);
            }
        });

        let cap = HangCap::new(Duration::from_secs(10));
        loop {
            match ready_rx.try_recv() {
                Ok(Ok(())) => break,
                Ok(Err(err)) => panic!("external X11 clipboard owner failed: {err}"),
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("external X11 clipboard owner exited before ready")
                }
                Err(mpsc::TryRecvError::Empty) => {
                    cap.assert_not_expired("waiting for external X11 clipboard owner");
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        Self {
            stop,
            join: Some(join),
        }
    }
}

impl Drop for X11ExternalOwner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn x11_read_external_clipboard(display_name: &str) -> Vec<u8> {
    let display_c = CString::new(display_name).expect("valid DISPLAY");
    let xlib = xlib::Xlib::open().expect("open Xlib");
    let cap = HangCap::new(Duration::from_secs(10));
    // SAFETY: short-lived Display opened, used, and closed on this thread.
    unsafe {
        let dpy = (xlib.XOpenDisplay)(display_c.as_ptr());
        assert!(!dpy.is_null(), "XOpenDisplay failed for {display_name}");
        let root = (xlib.XDefaultRootWindow)(dpy);
        let win = (xlib.XCreateSimpleWindow)(dpy, root, 0, 0, 1, 1, 0, 0, 0);
        let atom = |name: &CStr| (xlib.XInternAtom)(dpy, name.as_ptr(), 0);
        let clipboard = atom(c"CLIPBOARD");
        let utf8_string = atom(c"UTF8_STRING");
        let prop = atom(c"NEOMACS_EXT_CLIP_READ");

        (xlib.XConvertSelection)(dpy, clipboard, utf8_string, prop, win, xlib::CurrentTime);
        (xlib.XFlush)(dpy);

        let conn_fd = (xlib.XConnectionNumber)(dpy);
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 50_000_000,
        };
        loop {
            cap.assert_not_expired("waiting for X11 SelectionNotify from Neomacs");
            while (xlib.XPending)(dpy) > 0 {
                let mut ev: xlib::XEvent = std::mem::zeroed();
                (xlib.XNextEvent)(dpy, &mut ev);
                if ev.get_type() == xlib::SelectionNotify {
                    let sel = ev.selection;
                    assert_ne!(
                        sel.property, 0,
                        "Neomacs declined UTF8_STRING X11 CLIPBOARD request"
                    );
                    let mut actual_type: xlib::Atom = 0;
                    let mut actual_format: c_int = 0;
                    let mut nitems: c_ulong = 0;
                    let mut bytes_after: c_ulong = 0;
                    let mut data: *mut c_uchar = ptr::null_mut();
                    let status = (xlib.XGetWindowProperty)(
                        dpy,
                        win,
                        sel.property,
                        0,
                        c_long::MAX / 4,
                        1,
                        xlib::AnyPropertyType as c_ulong,
                        &mut actual_type,
                        &mut actual_format,
                        &mut nitems,
                        &mut bytes_after,
                        &mut data,
                    );
                    assert_eq!(status, xlib::Success as c_int);
                    assert_eq!(actual_format, 8);
                    let slice = std::slice::from_raw_parts(data, nitems as usize).to_vec();
                    if !data.is_null() {
                        (xlib.XFree)(data.cast());
                    }
                    (xlib.XDestroyWindow)(dpy, win);
                    (xlib.XCloseDisplay)(dpy);
                    return slice;
                }
            }
            let borrowed = BorrowedFd::borrow_raw(conn_fd);
            let mut fds = [PollFd::new(&borrowed, PollFlags::IN)];
            let _ = poll(&mut fds, Some(&timeout));
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal external Wayland CLIPBOARD owner & reader: prefers
// ext-data-control-v1 and falls back to zwlr-data-control-v1 so Ubuntu 24.04
// CI runners (Sway 1.9 / wlroots 0.17) and newer Sway (>= 1.11 / wlroots 0.19)
// both work without external CLI tools.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum DataControlProtocol {
    Auto,
    WlrOnly,
}

/// Which selection an external data-control owner publishes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DataControlSelection {
    Clipboard,
    Primary,
}

#[derive(Default)]
struct WlOfferMimes(Mutex<Vec<String>>);

struct WlExternalState {
    payload: &'static [u8],
    ext_offers: Vec<ext_data_control_offer_v1::ExtDataControlOfferV1>,
    ext_selection: Option<ext_data_control_offer_v1::ExtDataControlOfferV1>,
    ext_primary: Option<ext_data_control_offer_v1::ExtDataControlOfferV1>,
    wlr_offers: Vec<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1>,
    wlr_selection: Option<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1>,
    wlr_primary: Option<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1>,
    cancelled: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for WlExternalState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(WlExternalState: ignore wl_seat::WlSeat);
delegate_noop!(WlExternalState: ignore ext_data_control_manager_v1::ExtDataControlManagerV1);
delegate_noop!(WlExternalState: ignore zwlr_data_control_manager_v1::ZwlrDataControlManagerV1);

impl Dispatch<ext_data_control_device_v1::ExtDataControlDeviceV1, ()> for WlExternalState {
    fn event(
        state: &mut Self,
        _: &ext_data_control_device_v1::ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => state.ext_offers.push(id),
            ext_data_control_device_v1::Event::Selection { id } => state.ext_selection = id,
            ext_data_control_device_v1::Event::PrimarySelection { id } => {
                state.ext_primary = id;
            }
            _ => {}
        }
    }

    event_created_child!(
        WlExternalState,
        ext_data_control_device_v1::ExtDataControlDeviceV1,
        [
            ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE =>
                (ext_data_control_offer_v1::ExtDataControlOfferV1, WlOfferMimes::default()),
            ext_data_control_device_v1::EVT_PRIMARY_SELECTION_OPCODE =>
                (ext_data_control_offer_v1::ExtDataControlOfferV1, WlOfferMimes::default()),
        ]
    );
}

impl Dispatch<ext_data_control_offer_v1::ExtDataControlOfferV1, WlOfferMimes> for WlExternalState {
    fn event(
        _: &mut Self,
        _: &ext_data_control_offer_v1::ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        mimes: &WlOfferMimes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            mimes.0.lock().unwrap().push(mime_type);
        }
    }
}

impl Dispatch<ext_data_control_source_v1::ExtDataControlSourceV1, ()> for WlExternalState {
    fn event(
        state: &mut Self,
        _: &ext_data_control_source_v1::ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { fd, .. } => {
                let mut file = fs::File::from(fd);
                let _ = file.write_all(state.payload);
            }
            ext_data_control_source_v1::Event::Cancelled => {
                state.cancelled = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<zwlr_data_control_device_v1::ZwlrDataControlDeviceV1, ()> for WlExternalState {
    fn event(
        state: &mut Self,
        _: &zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => state.wlr_offers.push(id),
            zwlr_data_control_device_v1::Event::Selection { id } => state.wlr_selection = id,
            zwlr_data_control_device_v1::Event::PrimarySelection { id } => {
                state.wlr_primary = id;
            }
            _ => {}
        }
    }

    event_created_child!(
        WlExternalState,
        zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        [
            zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE =>
                (zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, WlOfferMimes::default()),
            zwlr_data_control_device_v1::EVT_PRIMARY_SELECTION_OPCODE =>
                (zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, WlOfferMimes::default()),
        ]
    );
}

impl Dispatch<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, WlOfferMimes>
    for WlExternalState
{
    fn event(
        _: &mut Self,
        _: &zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        mimes: &WlOfferMimes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            mimes.0.lock().unwrap().push(mime_type);
        }
    }
}

impl Dispatch<zwlr_data_control_source_v1::ZwlrDataControlSourceV1, ()> for WlExternalState {
    fn event(
        state: &mut Self,
        _: &zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, .. } => {
                let mut file = fs::File::from(fd);
                let _ = file.write_all(state.payload);
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                state.cancelled = true;
            }
            _ => {}
        }
    }
}

enum BoundDataControlOwner {
    Ext {
        manager: ext_data_control_manager_v1::ExtDataControlManagerV1,
        device: ext_data_control_device_v1::ExtDataControlDeviceV1,
        source: ext_data_control_source_v1::ExtDataControlSourceV1,
    },
    Wlr {
        manager: zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        device: zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        source: zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
    },
}

impl BoundDataControlOwner {
    fn destroy(self) {
        match self {
            Self::Ext {
                manager,
                device,
                source,
            } => {
                source.destroy();
                device.destroy();
                manager.destroy();
            }
            Self::Wlr {
                manager,
                device,
                source,
            } => {
                source.destroy();
                device.destroy();
                manager.destroy();
            }
        }
    }
}

struct WaylandExternalOwner {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl WaylandExternalOwner {
    fn start(
        socket: PathBuf,
        payload: &'static [u8],
        protocol: DataControlProtocol,
        selection: DataControlSelection,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

        let join = thread::spawn(move || {
            let stream = match UnixStream::connect(&socket) {
                Ok(s) => s,
                Err(err) => {
                    let _ = ready_tx.send(Err(format!("connect Wayland socket: {err}")));
                    return;
                }
            };
            let conn = Connection::from_socket(stream).expect("Wayland connection");
            let (globals, mut queue) = registry_queue_init::<WlExternalState>(&conn).unwrap();
            let qh = queue.handle();
            let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=5, ()).expect("bind wl_seat");

            let ext_try = match protocol {
                DataControlProtocol::Auto => globals
                    .bind::<ext_data_control_manager_v1::ExtDataControlManagerV1, _, _>(
                    &qh,
                    1..=1,
                    (),
                ),
                DataControlProtocol::WlrOnly => Err(BindError::NotPresent),
            };
            let owner = match ext_try {
                Ok(manager) => {
                    let device = manager.get_data_device(&seat, &qh, ());
                    let source = manager.create_data_source(&qh, ());
                    // Offer text/plain;charset=utf-8 first — the exact MIME type
                    // that previously triggered universal-newline CR stripping (#951).
                    source.offer("text/plain;charset=utf-8".to_owned());
                    source.offer("UTF8_STRING".to_owned());
                    match selection {
                        DataControlSelection::Clipboard => device.set_selection(Some(&source)),
                        DataControlSelection::Primary => {
                            device.set_primary_selection(Some(&source));
                        }
                    }
                    BoundDataControlOwner::Ext {
                        manager,
                        device,
                        source,
                    }
                }
                Err(BindError::NotPresent | BindError::UnsupportedVersion) => {
                    let manager: zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 =
                        globals.bind(&qh, 1..=2, ()).expect(
                            "compositor must advertise ext-data-control-v1 or zwlr-data-control-v1",
                        );
                    let device = manager.get_data_device(&seat, &qh, ());
                    let source = manager.create_data_source(&qh, ());
                    source.offer("text/plain;charset=utf-8".to_owned());
                    source.offer("UTF8_STRING".to_owned());
                    match selection {
                        DataControlSelection::Clipboard => device.set_selection(Some(&source)),
                        DataControlSelection::Primary => {
                            device.set_primary_selection(Some(&source));
                        }
                    }
                    BoundDataControlOwner::Wlr {
                        manager,
                        device,
                        source,
                    }
                }
            };

            let mut state = WlExternalState {
                payload,
                ext_offers: Vec::new(),
                ext_selection: None,
                ext_primary: None,
                wlr_offers: Vec::new(),
                wlr_selection: None,
                wlr_primary: None,
                cancelled: false,
            };
            queue.roundtrip(&mut state).unwrap();
            let _ = ready_tx.send(Ok(()));

            let timeout = Timespec {
                tv_sec: 0,
                tv_nsec: 50_000_000,
            };
            while !stop_thread.load(Ordering::Relaxed) && !state.cancelled {
                let _ = queue.dispatch_pending(&mut state);
                let _ = queue.flush();
                if let Some(guard) = queue.prepare_read() {
                    let fd = guard.connection_fd();
                    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                    let ready = poll(&mut fds, Some(&timeout)).is_ok()
                        && fds[0]
                            .revents()
                            .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP);
                    if ready {
                        let _ = guard.read();
                    }
                }
            }
            for offer in state.ext_offers.drain(..) {
                offer.destroy();
            }
            for offer in state.wlr_offers.drain(..) {
                offer.destroy();
            }
            owner.destroy();
            let _ = conn.flush();
        });

        let cap = HangCap::new(Duration::from_secs(10));
        loop {
            match ready_rx.try_recv() {
                Ok(Ok(())) => break,
                Ok(Err(err)) => panic!("external Wayland clipboard owner failed: {err}"),
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("external Wayland clipboard owner exited before ready")
                }
                Err(mpsc::TryRecvError::Empty) => {
                    cap.assert_not_expired("waiting for external Wayland clipboard owner");
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        Self {
            stop,
            join: Some(join),
        }
    }
}

impl Drop for WaylandExternalOwner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Wait until `fd` reports readable: the peer holding the pipe's write end has
/// queued bytes, which is the observed receipt that a transfer started. The
/// poll timeout is only a wake-up interval; `cap` is the bound.
fn wait_for_pipe_readable(fd: BorrowedFd<'_>, cap: &HangCap, label: &str) {
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    loop {
        cap.assert_not_expired(label);
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => continue,
            Ok(_) => {
                if fds[0]
                    .revents()
                    .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP)
                {
                    return;
                }
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => panic!("poll {label}: {err}"),
        }
    }
}

/// Wait until every write end of `fd`'s pipe is closed. For a selection
/// transfer this is the receipt that the source dropped its writer (its idle
/// deadline) rather than merely stopping to write. The poll timeout is only a
/// wake-up interval; `cap` is the bound.
fn wait_for_pipe_writer_closed(fd: BorrowedFd<'_>, cap: &HangCap, label: &str) {
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    loop {
        cap.assert_not_expired(label);
        let mut fds = [PollFd::new(&fd, PollFlags::IN | PollFlags::HUP)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => continue,
            Ok(_) => {
                if fds[0].revents().contains(PollFlags::HUP) {
                    return;
                }
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => panic!("poll {label}: {err}"),
        }
    }
}

fn read_pipe_to_end(reader: &mut std::io::PipeReader, label: &str) -> Vec<u8> {
    let cap = HangCap::new(Duration::from_secs(10));
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 100_000_000,
    };
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        cap.assert_not_expired(label);
        let mut fds = [PollFd::new(reader, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => panic!("poll external Wayland clipboard pipe: {err}"),
        }
        match reader.read(&mut chunk) {
            Ok(0) => return bytes,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => panic!("read external Wayland clipboard pipe: {err}"),
        }
    }
}

fn wayland_read_external_clipboard(socket: &Path, protocol: DataControlProtocol) -> Vec<u8> {
    wayland_read_external_clipboard_mime(socket, protocol, None)
}

fn wayland_read_external_clipboard_mime(
    socket: &Path,
    protocol: DataControlProtocol,
    required_mime: Option<&str>,
) -> Vec<u8> {
    let conn = Connection::from_socket(UnixStream::connect(socket).unwrap()).unwrap();
    let (globals, mut queue): (_, EventQueue<WlExternalState>) =
        registry_queue_init(&conn).unwrap();
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=5, ()).expect("bind wl_seat");
    let mut state = WlExternalState {
        payload: b"",
        ext_offers: Vec::new(),
        ext_selection: None,
        ext_primary: None,
        wlr_offers: Vec::new(),
        wlr_selection: None,
        wlr_primary: None,
        cancelled: false,
    };

    let ext_try = match protocol {
        DataControlProtocol::Auto => globals
            .bind::<ext_data_control_manager_v1::ExtDataControlManagerV1, _, _>(&qh, 1..=1, ()),
        DataControlProtocol::WlrOnly => Err(BindError::NotPresent),
    };

    let bytes = match ext_try {
        Ok(manager) => {
            let device = manager.get_data_device(&seat, &qh, ());
            queue.roundtrip(&mut state).unwrap();
            let offer = state
                .ext_selection
                .as_ref()
                .expect("Neomacs must publish CLIPBOARD to Wayland compositor (ext-data-control)");
            let mimes = offer
                .data::<WlOfferMimes>()
                .map(|m| m.0.lock().unwrap().clone())
                .unwrap_or_default();
            let chosen = match required_mime {
                Some(required) => {
                    assert!(
                        mimes.iter().any(|offered| offered == required),
                        "Neomacs Wayland offer does not advertise {required:?}: {mimes:?}"
                    );
                    required
                }
                None => ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
                    .into_iter()
                    .find(|m| mimes.iter().any(|offered| offered == m))
                    .unwrap_or_else(|| panic!("no text MIME in Neomacs Wayland offer: {mimes:?}")),
            };
            let (mut reader, writer) = std::io::pipe().unwrap();
            offer.receive(chosen.to_owned(), writer.as_fd());
            drop(writer);
            conn.flush().unwrap();
            let bytes = read_pipe_to_end(&mut reader, "reading external Wayland CLIPBOARD (ext)");
            for offer in state.ext_offers.drain(..) {
                offer.destroy();
            }
            device.destroy();
            manager.destroy();
            bytes
        }
        Err(BindError::NotPresent | BindError::UnsupportedVersion) => {
            let manager: zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 = globals
                .bind(&qh, 1..=2, ())
                .expect("compositor must advertise ext-data-control-v1 or zwlr-data-control-v1");
            let device = manager.get_data_device(&seat, &qh, ());
            queue.roundtrip(&mut state).unwrap();
            let offer = state
                .wlr_selection
                .as_ref()
                .expect("Neomacs must publish CLIPBOARD to Wayland compositor (wlr-data-control)");
            let mimes = offer
                .data::<WlOfferMimes>()
                .map(|m| m.0.lock().unwrap().clone())
                .unwrap_or_default();
            let chosen = match required_mime {
                Some(required) => {
                    assert!(
                        mimes.iter().any(|offered| offered == required),
                        "Neomacs Wayland offer does not advertise {required:?}: {mimes:?}"
                    );
                    required
                }
                None => ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
                    .into_iter()
                    .find(|m| mimes.iter().any(|offered| offered == m))
                    .unwrap_or_else(|| panic!("no text MIME in Neomacs Wayland offer: {mimes:?}")),
            };
            let (mut reader, writer) = std::io::pipe().unwrap();
            offer.receive(chosen.to_owned(), writer.as_fd());
            drop(writer);
            conn.flush().unwrap();
            let bytes = read_pipe_to_end(&mut reader, "reading external Wayland CLIPBOARD (wlr)");
            for offer in state.wlr_offers.drain(..) {
                offer.destroy();
            }
            device.destroy();
            manager.destroy();
            bytes
        }
    };
    let _ = conn.flush();
    bytes
}

/// Whether any client currently owns CLIPBOARD, observed through data-control.
fn wayland_external_selection_present(socket: &Path) -> bool {
    let conn = Connection::from_socket(UnixStream::connect(socket).unwrap()).unwrap();
    let (globals, mut queue): (_, EventQueue<WlExternalState>) =
        registry_queue_init(&conn).unwrap();
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=5, ()).expect("bind wl_seat");
    let mut state = WlExternalState {
        payload: b"",
        ext_offers: Vec::new(),
        ext_selection: None,
        ext_primary: None,
        wlr_offers: Vec::new(),
        wlr_selection: None,
        wlr_primary: None,
        cancelled: false,
    };
    match globals.bind::<ext_data_control_manager_v1::ExtDataControlManagerV1, _, _>(&qh, 1..=1, ())
    {
        Ok(manager) => {
            let device = manager.get_data_device(&seat, &qh, ());
            queue.roundtrip(&mut state).unwrap();
            let present = state.ext_selection.is_some();
            device.destroy();
            manager.destroy();
            let _ = conn.flush();
            present
        }
        Err(_) => {
            let manager: zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 = globals
                .bind(&qh, 1..=2, ())
                .expect("compositor must advertise a data-control manager");
            let device = manager.get_data_device(&seat, &qh, ());
            queue.roundtrip(&mut state).unwrap();
            let present = state.wlr_selection.is_some();
            device.destroy();
            manager.destroy();
            let _ = conn.flush();
            present
        }
    }
}

fn wait_for_file(path: &Path, label: &str) {
    let cap = HangCap::new(Duration::from_secs(20));
    loop {
        if path.exists() {
            return;
        }
        cap.assert_not_expired(label);
        thread::sleep(Duration::from_millis(20));
    }
}

fn set_process_xauthority(session_env: &[(String, String)]) {
    // Nextest runs each test in its own process; set XAUTHORITY before spawning
    // helper threads so XOpenDisplay authenticates to this private Xvfb.
    // SAFETY: called before spawning helper threads in this test process.
    unsafe {
        match session_env.iter().find(|(k, _)| k == "XAUTHORITY") {
            Some((_, val)) => std::env::set_var("XAUTHORITY", val),
            None => std::env::remove_var("XAUTHORITY"),
        }
    }
}

#[test]
fn clipboard_crlf_kill_ring_and_external_round_trip_matches_gnu_on_x11() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-clipboard-crlf-x11")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();

    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned GUI oracle"
    );
    let neo = neo_binary(&root);
    let probe_file = write_mixed_eol_file(&artifacts);

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .unwrap();
    set_process_xauthority(&session.env());
    let display_name = session
        .env()
        .iter()
        .find(|(k, _)| k == "DISPLAY")
        .map(|(_, v)| v.clone())
        .expect("Xvfb DISPLAY");

    // 1. GNU Emacs 31.1 oracle with external X11 owner seeded to mixed CR/CRLF.
    let gnu_scratch = neomacs_test_env::TestScratchDir::new("gui-clipboard-crlf-x11-gnu")
        .expect("create owned GNU scratch");
    fs::create_dir_all(&gnu_scratch).unwrap();
    let gnu_records = {
        let _ext_owner = X11ExternalOwner::start(&display_name, EXTERNAL_MIXED_BYTES);
        run_probe(
            &root,
            &gnu_scratch,
            GuiBackend::LinuxX11,
            &session.env(),
            oracle.executable_path(),
            &ProbeEnv {
                mode: "kill-ring",
                probe_file: Some(&probe_file),
                expect_external_read: true,
                publish_ready: None,
                publish_done: None,
            },
        )
    };
    assert_expected_crlf_records(&gnu_records, true);

    // 2. Neomacs X11: read from external X11 owner, run kill-ring-save + yank,
    //    and let an external X11 client read back the killed CRLF line.
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clipboard-crlf-x11-neo")
        .expect("create owned Neomacs scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let publish_ready = neo_scratch.join("publish.ready");
    let publish_done = neo_scratch.join("publish.done");

    let _ext_owner = X11ExternalOwner::start(&display_name, EXTERNAL_MIXED_BYTES);
    let reader_display = display_name.clone();
    let reader_ready = publish_ready.clone();
    let reader_done = publish_done.clone();
    let external_reader = thread::spawn(move || {
        wait_for_file(&reader_ready, "waiting for Neomacs X11 CLIPBOARD publish");
        let bytes = x11_read_external_clipboard(&reader_display);
        fs::write(&reader_done, b"done\n").expect("signal X11 external reader done");
        bytes
    });

    let neo_records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxX11,
        &session.env(),
        neo,
        &ProbeEnv {
            mode: "kill-ring",
            probe_file: Some(&probe_file),
            expect_external_read: true,
            publish_ready: Some(&publish_ready),
            publish_done: Some(&publish_done),
        },
    );
    let published_bytes = external_reader.join().expect("external X11 reader thread");

    assert_expected_crlf_records(&neo_records, true);
    assert_eq!(
        neo_records, gnu_records,
        "Neomacs X11 clipboard CRLF records must match GNU Emacs 31.1"
    );
    assert_eq!(
        published_bytes, KILLED_LINE_BYTES,
        "external X11 client must receive exact CRLF bytes killed by Neomacs"
    );
}

#[test]
fn clipboard_foreign_eol_detection_matches_gnu_on_x11() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-clipboard-foreign-eol-x11")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();

    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned GUI oracle"
    );
    let neo = neo_binary(&root);
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .unwrap();
    set_process_xauthority(&session.env());
    let display_name = session
        .env()
        .iter()
        .find(|(k, _)| k == "DISPLAY")
        .map(|(_, v)| v.clone())
        .expect("Xvfb DISPLAY");

    let cases: &[(&str, &'static [u8], &str, &str)] = &[
        ("uniform-crlf", UNIFORM_CRLF_BYTES, "a\nb\n", "a\r\nb\r\n"),
        ("uniform-cr", UNIFORM_CR_BYTES, "a\nb", "a\rb"),
        (
            "mixed-cr",
            EXTERNAL_MIXED_BYTES,
            "A\rB\n\rC\r\n\r\nD",
            "A\rB\n\rC\r\n\r\nD",
        ),
        (
            "mixed-file",
            MIXED_FILE_BYTES,
            "#include <stdlib.h>\r\n#include <stdio.h>\nother contents...\r\n",
            "#include <stdlib.h>\r\n#include <stdio.h>\nother contents...\r\n",
        ),
        (
            "utf8-crlf",
            UTF8_CRLF_BYTES,
            "héllo\nworld\n",
            "héllo\r\nworld\r\n",
        ),
    ];

    for (label, payload, expected_decoded, expected_raw) in cases {
        let gnu_scratch =
            neomacs_test_env::TestScratchDir::new(&format!("gui-clip-feol-x11-gnu-{label}"))
                .expect("create owned GNU scratch");
        fs::create_dir_all(&gnu_scratch).unwrap();
        let gnu_records = {
            let _ext_owner = X11ExternalOwner::start(&display_name, payload);
            run_probe(
                &root,
                &gnu_scratch,
                GuiBackend::LinuxX11,
                &session.env(),
                oracle.executable_path(),
                &ProbeEnv {
                    mode: "foreign-eol",
                    probe_file: None,
                    expect_external_read: false,
                    publish_ready: None,
                    publish_done: None,
                },
            )
        };
        assert_expected_foreign_eol_records(&gnu_records, label, expected_decoded, expected_raw);

        let neo_scratch =
            neomacs_test_env::TestScratchDir::new(&format!("gui-clip-feol-x11-neo-{label}"))
                .expect("create owned Neomacs scratch");
        fs::create_dir_all(&neo_scratch).unwrap();
        let neo_records = {
            let _ext_owner = X11ExternalOwner::start(&display_name, payload);
            run_probe(
                &root,
                &neo_scratch,
                GuiBackend::LinuxX11,
                &session.env(),
                neo.clone(),
                &ProbeEnv {
                    mode: "foreign-eol",
                    probe_file: None,
                    expect_external_read: false,
                    publish_ready: None,
                    publish_done: None,
                },
            )
        };
        assert_expected_foreign_eol_records(&neo_records, label, expected_decoded, expected_raw);
        assert_eq!(
            neo_records, gnu_records,
            "Neomacs X11 foreign-EOL case {label} must match GNU Emacs 31.1"
        );
    }
}

struct VirtualKeyboard(Child);

impl Drop for VirtualKeyboard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for_seat_keyboard_capability(socket: &Path) {
    struct SeatCapState {
        has_keyboard: bool,
    }
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for SeatCapState {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_seat::WlSeat, ()> for SeatCapState {
        fn event(
            state: &mut Self,
            _: &wl_seat::WlSeat,
            event: wl_seat::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities {
                capabilities: wayland_client::WEnum::Value(caps),
            } = event
                && caps.contains(wl_seat::Capability::Keyboard)
            {
                state.has_keyboard = true;
            }
        }
    }

    let conn = Connection::from_socket(UnixStream::connect(socket).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<SeatCapState>(&conn).unwrap();
    let qh = queue.handle();
    let _seat: wl_seat::WlSeat = globals.bind(&qh, 1..=5, ()).expect("bind wl_seat");
    let mut state = SeatCapState {
        has_keyboard: false,
    };
    let cap = HangCap::new(Duration::from_secs(10));
    while !state.has_keyboard {
        cap.assert_not_expired("waiting for Sway seat0 WL_SEAT_CAPABILITY_KEYBOARD");
        queue.roundtrip(&mut state).unwrap();
        if !state.has_keyboard {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn clipboard_crlf_kill_ring_and_external_round_trip_on_wayland() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-clipboard-crlf-wayland")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();

    let sway = neomacs_infra::display::start_sway(
        &artifacts.join("sway"),
        "output * resolution 1000x700\nxwayland disable\nseat seat0 fallback true\ndefault_border none\n",
    )
    .expect("start private headless sway");

    let runtime_dir = sway
        .env()
        .iter()
        .find(|(k, _)| k == "XDG_RUNTIME_DIR")
        .map(|(_, v)| PathBuf::from(v))
        .expect("Sway XDG_RUNTIME_DIR");
    let wl_display = sway
        .env()
        .iter()
        .find(|(k, _)| k == "WAYLAND_DISPLAY")
        .map(|(_, v)| v.clone())
        .expect("Sway WAYLAND_DISPLAY");
    let socket = runtime_dir.join(&wl_display);

    // Hold one idle virtual keyboard so headless Sway (`WLR_LIBINPUT_NO_DEVICES=1`)
    // advertises `WL_SEAT_CAPABILITY_KEYBOARD` and delivers `wl_keyboard::enter`
    // focus serials to Neomacs (same setup as `close_confirmation.rs`).
    let _keyboard = VirtualKeyboard(
        Command::new(std::env::var_os("NEOMACS_GUI_WTYPE").unwrap_or_else(|| "wtype".into()))
            .args(["-s", "120000"])
            .envs(sway.env().iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("install wtype"),
    );
    wait_for_seat_keyboard_capability(&socket);

    let neo = neo_binary(&root);
    let probe_file = write_mixed_eol_file(&artifacts);

    // 1. Kill-ring M-w / C-y + external Wayland copy TO and FROM Neomacs.
    //    Uses `Auto` (ext-data-control-v1 with automatic fallback to
    //    zwlr-data-control-v1 on wlroots 0.17 / Ubuntu 24.04 Sway 1.9).
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clipboard-crlf-wayland-neo")
        .expect("create owned Neomacs Wayland scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let publish_ready = neo_scratch.join("publish.ready");
    let publish_done = neo_scratch.join("publish.done");

    let _ext_owner = WaylandExternalOwner::start(
        socket.clone(),
        EXTERNAL_MIXED_BYTES,
        DataControlProtocol::Auto,
        DataControlSelection::Clipboard,
    );
    let reader_socket = socket.clone();
    let reader_ready = publish_ready.clone();
    let reader_done = publish_done.clone();
    let external_reader = thread::spawn(move || {
        wait_for_file(
            &reader_ready,
            "waiting for Neomacs Wayland CLIPBOARD publish",
        );
        let bytes = wayland_read_external_clipboard(&reader_socket, DataControlProtocol::Auto);
        fs::write(&reader_done, b"done\n").expect("signal Wayland external reader done");
        bytes
    });

    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        sway.env(),
        neo.clone(),
        &ProbeEnv {
            mode: "kill-ring",
            probe_file: Some(&probe_file),
            expect_external_read: true,
            publish_ready: Some(&publish_ready),
            publish_done: Some(&publish_done),
        },
    );
    let published_bytes = external_reader
        .join()
        .expect("external Wayland reader thread");

    assert_expected_crlf_records(&records, true);
    assert_eq!(
        published_bytes, KILLED_LINE_BYTES,
        "external Wayland client must receive exact CRLF bytes killed by Neomacs"
    );

    // 2. Foreign EOL detection on Wayland (also explicitly exercising the
    //    `zwlr_data_control_manager_v1` fallback path that Ubuntu 24.04 CI
    //    Sway 1.9 / wlroots 0.17 uses).
    let foreign_cases: &[(&str, &'static [u8], &str, &str, DataControlProtocol)] = &[
        (
            "uniform-crlf-wlr",
            UNIFORM_CRLF_BYTES,
            "a\nb\n",
            "a\r\nb\r\n",
            DataControlProtocol::WlrOnly,
        ),
        (
            "uniform-cr",
            UNIFORM_CR_BYTES,
            "a\nb",
            "a\rb",
            DataControlProtocol::Auto,
        ),
        (
            "utf8-crlf",
            UTF8_CRLF_BYTES,
            "héllo\nworld\n",
            "héllo\r\nworld\r\n",
            DataControlProtocol::Auto,
        ),
    ];
    for (label, payload, expected_decoded, expected_raw, protocol) in foreign_cases {
        let scratch = neomacs_test_env::TestScratchDir::new(&format!("gui-clip-feol-wl-{label}"))
            .expect("create owned Wayland foreign-EOL scratch");
        fs::create_dir_all(&scratch).unwrap();
        let wl_records = {
            let _ext_owner = WaylandExternalOwner::start(
                socket.clone(),
                payload,
                *protocol,
                DataControlSelection::Clipboard,
            );
            run_probe(
                &root,
                &scratch,
                GuiBackend::LinuxWayland,
                sway.env(),
                neo.clone(),
                &ProbeEnv {
                    mode: "foreign-eol",
                    probe_file: None,
                    expect_external_read: false,
                    publish_ready: None,
                    publish_done: None,
                },
            )
        };
        assert_expected_foreign_eol_records(&wl_records, label, expected_decoded, expected_raw);
    }
}

struct WestonChild(Child);

impl Drop for WestonChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct WestonOwnerState {
    payload: &'static [u8],
    data_device_manager: wl_data_device_manager::WlDataDeviceManager,
    data_device: wl_data_device::WlDataDevice,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    surface: Option<wl_surface::WlSurface>,
    xdg_surface: Option<xdg_surface::XdgSurface>,
    xdg_toplevel: Option<xdg_toplevel::XdgToplevel>,
    buffer: Option<wl_buffer::WlBuffer>,
    source: Option<wl_data_source::WlDataSource>,
    offers: Vec<wl_data_offer::WlDataOffer>,
    /// MIME lists of every selection offer this client received, in arrival
    /// order. Neomacs's own source carries its private marker MIME; a
    /// focus-only owner can therefore observe whether Neomacs still owns the
    /// seat selection after an unfocused disown.
    offer_mimes: Arc<Mutex<Vec<Vec<String>>>>,
    /// Whether taking focus also claims CLIPBOARD. A focus-only owner leaves
    /// Neomacs's own selection untouched, which is what an unfocused-disown
    /// row needs.
    publish_selection: bool,
    published: bool,
    cancelled: bool,
    cancelled_flag: Arc<AtomicBool>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for WestonOwnerState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(WestonOwnerState: ignore wl_compositor::WlCompositor);
delegate_noop!(WestonOwnerState: ignore wl_surface::WlSurface);
delegate_noop!(WestonOwnerState: ignore wl_shm::WlShm);
delegate_noop!(WestonOwnerState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(WestonOwnerState: ignore wl_buffer::WlBuffer);
delegate_noop!(WestonOwnerState: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(WestonOwnerState: ignore xdg_toplevel::XdgToplevel);

impl Dispatch<wl_data_device::WlDataDevice, ()> for WestonOwnerState {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Keep offers alive. Weston's `destroy_data_offer` treats destroying
        // the offer of a live selection source as a drag finish and sends
        // `cancelled` to that source, which would drop the selection the test
        // is about to read.
        if let wl_data_device::Event::DataOffer { id } = event {
            state.offers.push(id);
            if let Ok(mut log) = state.offer_mimes.lock() {
                log.push(Vec::new());
            }
        }
    }

    event_created_child!(WestonOwnerState, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_seat::WlSeat, ()> for WestonOwnerState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
            && caps.contains(wl_seat::Capability::Keyboard)
            && state.keyboard.is_none()
        {
            state.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WestonOwnerState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Enter { serial, .. } = event
            && !state.published
        {
            if state.publish_selection {
                let source = state.data_device_manager.create_data_source(qh, ());
                source.offer("text/plain;charset=utf-8".to_owned());
                source.offer("UTF8_STRING".to_owned());
                state.data_device.set_selection(Some(&source), serial);
                state.source = Some(source);
            }
            state.published = true;
        }
    }
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for WestonOwnerState {
    fn event(
        state: &mut Self,
        offer: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            let _ = offer;
            if let Ok(mut log) = state.offer_mimes.lock()
                && let Some(mimes) = log.last_mut()
            {
                mimes.push(mime_type);
            }
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for WestonOwnerState {
    fn event(
        state: &mut Self,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { fd, .. } => {
                let mut f = fs::File::from(fd);
                let _ = f.write_all(state.payload);
            }
            wl_data_source::Event::Cancelled => {
                source.destroy();
                state.source = None;
                state.cancelled = true;
                state.cancelled_flag.store(true, Ordering::Release);
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for WestonOwnerState {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for WestonOwnerState {
    fn event(
        state: &mut Self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            if let (Some(surface), Some(buffer)) = (&state.surface, &state.buffer) {
                surface.attach(Some(buffer), 0, 0);
                surface.damage(0, 0, 64, 64);
                surface.commit();
            }
        }
    }
}

/// Core `wl_data_device` external clipboard owner for compositors without
/// `data-control` (such as Weston / WSLg). Maps a tiny XDG toplevel to obtain
/// a `wl_keyboard::enter` serial, calls `set_selection`, and can unmap its
/// surface while keeping the connection and `wl_data_source` alive to serve
/// `wl_data_source::send` once Weston restores focus to Neomacs.
struct WestonExternalOwner {
    unmap_req: Arc<AtomicBool>,
    unmapped: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    offer_mimes: Arc<Mutex<Vec<Vec<String>>>>,
    join: Option<thread::JoinHandle<()>>,
}

impl WestonExternalOwner {
    fn start(socket: PathBuf, payload: &'static [u8]) -> Self {
        Self::start_with(socket, payload, true)
    }

    /// Map a focused window without claiming CLIPBOARD.
    fn start_focus_only(socket: PathBuf) -> Self {
        Self::start_with(socket, b"", false)
    }

    fn start_with(socket: PathBuf, payload: &'static [u8], publish_selection: bool) -> Self {
        let published = Arc::new(AtomicBool::new(false));
        let published_thread = Arc::clone(&published);
        let unmap_req = Arc::new(AtomicBool::new(false));
        let unmap_req_thread = Arc::clone(&unmap_req);
        let unmapped = Arc::new(AtomicBool::new(false));
        let unmapped_thread = Arc::clone(&unmapped);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_thread = Arc::clone(&cancelled);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let offer_mimes = Arc::new(Mutex::new(Vec::new()));
        let offer_mimes_thread = Arc::clone(&offer_mimes);

        let join = thread::spawn(move || {
            let stream = UnixStream::connect(&socket).expect("connect Weston socket");
            let conn = Connection::from_socket(stream).expect("Weston Wayland connection");
            let (globals, mut queue) = registry_queue_init::<WestonOwnerState>(&conn).unwrap();
            let qh = queue.handle();

            let compositor: wl_compositor::WlCompositor =
                globals.bind(&qh, 1..=4, ()).expect("bind wl_compositor");
            let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).expect("bind wl_shm");
            let wm_base: xdg_wm_base::XdgWmBase =
                globals.bind(&qh, 1..=2, ()).expect("bind xdg_wm_base");
            let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=5, ()).expect("bind wl_seat");
            let data_device_manager: wl_data_device_manager::WlDataDeviceManager = globals
                .bind(&qh, 1..=3, ())
                .expect("bind wl_data_device_manager");
            let data_device = data_device_manager.get_data_device(&seat, &qh, ());

            let width = 64i32;
            let height = 64i32;
            let stride = width * 4;
            let size = (stride * height) as u64;
            let memfd = rustix::fs::memfd_create(
                c"neomacs-weston-clip-owner",
                rustix::fs::MemfdFlags::CLOEXEC,
            )
            .expect("memfd_create");
            rustix::fs::ftruncate(&memfd, size).expect("ftruncate");
            let pool = shm.create_pool(memfd.as_fd(), size as i32, &qh, ());
            let buffer =
                pool.create_buffer(0, width, height, stride, wl_shm::Format::Xrgb8888, &qh, ());

            let surface = compositor.create_surface(&qh, ());
            let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
            let xdg_toplevel = xdg_surface.get_toplevel(&qh, ());
            xdg_toplevel.set_title("neomacs-weston-clipboard-owner".to_owned());
            surface.commit();

            let mut state = WestonOwnerState {
                payload,
                data_device_manager,
                data_device,
                keyboard: None,
                surface: Some(surface),
                xdg_surface: Some(xdg_surface),
                xdg_toplevel: Some(xdg_toplevel),
                buffer: Some(buffer),
                source: None,
                offers: Vec::new(),
                offer_mimes: offer_mimes_thread,
                publish_selection,
                published: false,
                cancelled: false,
                cancelled_flag: Arc::clone(&cancelled_thread),
            };

            let timeout = Timespec {
                tv_sec: 0,
                tv_nsec: 25_000_000,
            };
            while !stop_thread.load(Ordering::Relaxed) && !state.cancelled {
                let _ = queue.dispatch_pending(&mut state);
                if state.published && !published_thread.load(Ordering::Relaxed) {
                    let _ = queue.roundtrip(&mut state);
                    published_thread.store(true, Ordering::Release);
                }
                if unmap_req_thread.load(Ordering::Acquire)
                    && !unmapped_thread.load(Ordering::Relaxed)
                {
                    if let Some(toplevel) = state.xdg_toplevel.take() {
                        toplevel.destroy();
                    }
                    if let Some(xdg_surface) = state.xdg_surface.take() {
                        xdg_surface.destroy();
                    }
                    if let Some(surface) = state.surface.take() {
                        surface.destroy();
                    }
                    let _ = queue.roundtrip(&mut state);
                    unmapped_thread.store(true, Ordering::Release);
                }
                let _ = queue.flush();
                if let Some(guard) = queue.prepare_read() {
                    let fd = guard.connection_fd();
                    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                    let ready = poll(&mut fds, Some(&timeout)).is_ok()
                        && fds[0]
                            .revents()
                            .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP);
                    if ready {
                        let _ = guard.read();
                    } else {
                        drop(guard);
                    }
                }
            }
            let _ = pool;
        });

        let cap = HangCap::new(Duration::from_secs(15));
        while !published.load(Ordering::Acquire) {
            cap.assert_not_expired("waiting for WestonExternalOwner to receive focus");
            thread::sleep(Duration::from_millis(20));
        }
        Self {
            unmap_req,
            unmapped,
            cancelled,
            stop,
            offer_mimes,
            join: Some(join),
        }
    }

    /// MIME lists of every selection offer this client saw, in arrival order.
    fn offer_mimes(&self) -> Vec<Vec<String>> {
        self.offer_mimes
            .lock()
            .map(|log| log.clone())
            .unwrap_or_default()
    }

    fn unmap_surface(&self) {
        self.unmap_req.store(true, Ordering::Release);
        let cap = HangCap::new(Duration::from_secs(10));
        while !self.unmapped.load(Ordering::Acquire) {
            assert!(
                !self.cancelled.load(Ordering::Acquire),
                "the external owner's selection was superseded before its surface unmapped"
            );
            cap.assert_not_expired("waiting for WestonExternalOwner surface unmap");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for WestonExternalOwner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[test]
fn clipboard_weston_focused_offer_reads_external_selection_changes() {
    const FIRST_PAYLOAD: &[u8] = b"weston-first-selection\r\n";
    const SECOND_PAYLOAD: &[u8] = b"weston-second-selection\r\n";

    let root = neomacs_infra::workspace_root();
    // The Wayland socket must fit `SUN_LEN` (108 bytes); `bounded` reserves a
    // short `/tmp` namespace for socket fixtures instead of the deep
    // worktree scratch root.
    let artifacts = neomacs_test_env::TestScratchDir::bounded("gui-clipboard-weston-focused")
        .expect("create owned short-path GUI scratch");
    let weston = start_nested_weston(&artifacts);
    let socket = weston.socket.clone();

    // 1. Seed Weston's CLIPBOARD from a real external Wayland client and unmap
    //    its surface while keeping its wl_data_source alive.
    let owner_1 = WestonExternalOwner::start(socket.clone(), FIRST_PAYLOAD);
    owner_1.unmap_surface();

    let neo = neo_binary(&root);
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clipboard-weston-neo")
        .expect("create owned Neomacs Weston scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let read1_done = neo_scratch.join("read1.done");
    let read2_go = neo_scratch.join("read2.go");

    // 2. After Neomacs completes the first CLIPBOARD read, replace Weston's
    //    CLIPBOARD from a second external client, unmap it so Weston restores
    //    keyboard focus to Neomacs, and signal the second CLIPBOARD read.
    let socket_for_second = socket.clone();
    let read1_done_for_thread = read1_done.clone();
    let read2_go_for_thread = read2_go.clone();
    let second_owner_thread = thread::spawn(move || {
        wait_for_file(
            &read1_done_for_thread,
            "waiting for Neomacs first Weston CLIPBOARD read",
        );
        let owner_2 = WestonExternalOwner::start(socket_for_second, SECOND_PAYLOAD);
        owner_2.unmap_surface();
        fs::write(&read2_go_for_thread, b"go\n").expect("signal second Weston read");
        owner_2
    });

    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        &weston.env,
        neo,
        &ProbeEnv {
            mode: "weston-two-reads",
            probe_file: None,
            expect_external_read: false,
            publish_ready: Some(&read1_done),
            publish_done: Some(&read2_go),
        },
    );
    let _owner_2 = second_owner_thread
        .join()
        .expect("second Weston external clipboard owner thread");
    drop(owner_1);

    let want_1 = format!(
        "CLIPBOARD-951 WESTON-READ-1 {}",
        expected_elisp_byte_list(FIRST_PAYLOAD)
    );
    let want_2 = format!(
        "CLIPBOARD-951 WESTON-READ-2 {}",
        expected_elisp_byte_list(SECOND_PAYLOAD)
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 WESTON-READ-1 "),
        want_1,
        "Neomacs must read the first external Weston selection via Winit's focused offer, not an empty secondary offer: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 WESTON-READ-2 "),
        want_2,
        "Neomacs must read the replaced external Weston selection via Winit's focused offer: {records:#?}"
    );
}

/// Exact custom MIME targets are advertised under their own spelling and
/// served verbatim over a live Wayland compositor.
#[test]
fn clipboard_sway_advertises_and_serves_exact_custom_mime_target() {
    const CUSTOM_MIME: &str = "application/x-neomacs-custom";
    const CUSTOM_PAYLOAD: &[u8] = b"custom-payload";

    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::bounded("gui-clip-custom-sway")
        .expect("create owned short-path GUI scratch");
    let (sway, socket, _keyboard) = start_own_takeover_sway(&artifacts);

    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clip-custom-sway-probe")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let ready = neo_scratch.join("custom.ready");
    let go = neo_scratch.join("custom.go");
    let (ready_t, go_t, socket_t) = (ready.clone(), go.clone(), socket.clone());
    let reader = thread::spawn(move || {
        wait_for_file(&ready_t, "waiting for Neomacs custom MIME selection");
        let bytes = wayland_read_external_clipboard_mime(
            &socket_t,
            DataControlProtocol::Auto,
            Some(CUSTOM_MIME),
        );
        fs::write(&go_t, b"done\n").expect("signal custom MIME read done");
        bytes
    });

    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        sway.env(),
        neo_binary(&root),
        &ProbeEnv {
            mode: "custom-mime-target",
            probe_file: None,
            expect_external_read: false,
            publish_ready: Some(&ready),
            publish_done: Some(&go),
        },
    );
    let bytes = reader.join().expect("custom MIME reader thread");

    assert_eq!(
        bytes, CUSTOM_PAYLOAD,
        "external Wayland client must receive bytes from the exact custom MIME target"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 CUSTOM-LOCAL "),
        "CLIPBOARD-951 CUSTOM-LOCAL \"custom-payload\"",
        "local conversion for the custom MIME target must succeed: {records:#?}"
    );
}

/// B1: after this process stores CLIPBOARD and another client replaces it, a
/// read must return the foreign selection. Ownership comes from this
/// process's outgoing source (`cancelled`), never from an incoming offer.
#[test]
fn clipboard_sway_own_store_then_foreign_takeover_reads_foreign() {
    const OWN: &str = "neomacs-own-kill";
    const FOREIGN: &[u8] = b"sway-foreign-selection";

    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-clip-own-sway")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let (sway, socket, _keyboard) = start_own_takeover_sway(&artifacts);

    let records = run_own_then_foreign_probe(
        &root,
        "gui-clip-own-sway-probe",
        sway.env(),
        &socket,
        "review-own-then-foreign",
        FOREIGN,
        DataControlSelection::Clipboard,
    );

    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-OWN "),
        format!("CLIPBOARD-951 REVIEW-OWN {}", expected_elisp_char_list(OWN)),
        "Neomacs must read back its own store before the takeover: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-AFTER-FOREIGN "),
        format!(
            "CLIPBOARD-951 REVIEW-AFTER-FOREIGN {}",
            expected_elisp_byte_list(FOREIGN)
        ),
        "after a foreign owner replaced CLIPBOARD, Neomacs must read the foreign text, not its stale own store: {records:#?}"
    );
}

/// Start headless Sway with one idle virtual keyboard, which advertises
/// `WL_SEAT_CAPABILITY_KEYBOARD` and delivers `wl_keyboard::enter` focus
/// serials to Neomacs.
fn start_own_takeover_sway(
    artifacts: &Path,
) -> (
    neomacs_infra::display::DisplaySession,
    PathBuf,
    VirtualKeyboard,
) {
    let sway = neomacs_infra::display::start_sway(
        &artifacts.join("sway"),
        "output * resolution 1000x700\nxwayland disable\nseat seat0 fallback true\ndefault_border none\n",
    )
    .expect("start private headless sway");
    let runtime_dir = sway
        .env()
        .iter()
        .find(|(k, _)| k == "XDG_RUNTIME_DIR")
        .map(|(_, v)| PathBuf::from(v))
        .unwrap();
    let wl_display = sway
        .env()
        .iter()
        .find(|(k, _)| k == "WAYLAND_DISPLAY")
        .map(|(_, v)| v.clone())
        .unwrap();
    let socket = runtime_dir.join(&wl_display);
    let keyboard = VirtualKeyboard(
        Command::new(std::env::var_os("NEOMACS_GUI_WTYPE").unwrap_or_else(|| "wtype".into()))
            .args(["-s", "120000"])
            .envs(sway.env().iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("install wtype"),
    );
    wait_for_seat_keyboard_capability(&socket);
    (sway, socket, keyboard)
}

/// Run the `own store, then external takeover` probe against a Sway socket.
fn run_own_then_foreign_probe(
    root: &Path,
    probe_name: &str,
    session_env: &[(String, String)],
    socket: &Path,
    mode: &str,
    foreign_payload: &'static [u8],
    owner_selection: DataControlSelection,
) -> Vec<String> {
    let neo = neo_binary(root);
    let neo_scratch =
        neomacs_test_env::TestScratchDir::new(probe_name).expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let ready = neo_scratch.join("own.ready");
    let go = neo_scratch.join("foreign.go");
    let (ready_t, go_t, socket_t) = (ready.clone(), go.clone(), socket.to_path_buf());
    let owner_thread = thread::spawn(move || {
        wait_for_file(&ready_t, "waiting for Neomacs own store");
        let owner = WaylandExternalOwner::start(
            socket_t,
            foreign_payload,
            DataControlProtocol::Auto,
            owner_selection,
        );
        fs::write(&go_t, b"go\n").expect("signal foreign takeover");
        owner
    });
    let records = run_probe(
        root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        session_env,
        neo,
        &ProbeEnv {
            mode,
            probe_file: None,
            expect_external_read: false,
            publish_ready: Some(&ready),
            publish_done: Some(&go),
        },
    );
    let _owner = owner_thread.join().expect("foreign owner thread");
    records
}

/// B1 for PRIMARY: the same source-ownership rule covers both selections.
#[test]
fn clipboard_sway_primary_own_store_then_foreign_takeover_reads_foreign() {
    const OWN: &str = "neomacs-own-kill";
    const FOREIGN: &[u8] = b"sway-primary-foreign";

    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-clip-own-sway-primary")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let (sway, socket, _keyboard) = start_own_takeover_sway(&artifacts);

    let records = run_own_then_foreign_probe(
        &root,
        "gui-clip-own-sway-primary-probe",
        sway.env(),
        &socket,
        "review-primary-own-then-foreign",
        FOREIGN,
        DataControlSelection::Primary,
    );

    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-PRIMARY-OWN "),
        format!(
            "CLIPBOARD-951 REVIEW-PRIMARY-OWN {}",
            expected_elisp_char_list(OWN)
        ),
        "Neomacs must read back its own PRIMARY store before the takeover: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-PRIMARY-AFTER-FOREIGN "),
        format!(
            "CLIPBOARD-951 REVIEW-PRIMARY-AFTER-FOREIGN {}",
            expected_elisp_byte_list(FOREIGN)
        ),
        "after a foreign owner replaced PRIMARY, Neomacs must read the foreign text, not its stale own store: {records:#?}"
    );
}

/// B1 on nested Weston: the foreign owner publishes through `wl_data_device`,
/// unmaps so Weston hands focus back to Neomacs, and Neomacs must read the
/// foreign selection through Winit's focused offer.
#[test]
fn clipboard_weston_own_store_then_foreign_takeover_reads_foreign() {
    const OWN: &str = "neomacs-own-kill";
    const FOREIGN: &[u8] = b"weston-second-selection";

    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::bounded("gui-clip-own-weston")
        .expect("create owned short-path GUI scratch");
    let weston = start_nested_weston(&artifacts);
    let socket = weston.socket.clone();

    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clip-own-weston-neo")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let ready = neo_scratch.join("own.ready");
    let go = neo_scratch.join("foreign.go");
    let socket_for_owner = socket.clone();
    let (ready_t, go_t) = (ready.clone(), go.clone());
    let owner_thread = thread::spawn(move || {
        wait_for_file(&ready_t, "waiting for Neomacs own Weston CLIPBOARD store");
        let owner = WestonExternalOwner::start(socket_for_owner, FOREIGN);
        owner.unmap_surface();
        fs::write(&go_t, b"go\n").expect("signal foreign Weston takeover");
        owner
    });

    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        &weston.env,
        neo_binary(&root),
        &ProbeEnv {
            mode: "review-own-then-foreign",
            probe_file: None,
            expect_external_read: false,
            publish_ready: Some(&ready),
            publish_done: Some(&go),
        },
    );
    let _owner = owner_thread.join().expect("foreign Weston owner thread");

    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-OWN "),
        format!("CLIPBOARD-951 REVIEW-OWN {}", expected_elisp_char_list(OWN)),
        "Neomacs must read back its own Weston store before the takeover: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-AFTER-FOREIGN "),
        format!(
            "CLIPBOARD-951 REVIEW-AFTER-FOREIGN {}",
            expected_elisp_byte_list(FOREIGN)
        ),
        "after a foreign owner replaced CLIPBOARD, Neomacs must read the foreign text, not its stale own store: {records:#?}"
    );
}

/// Weston advertises no primary-selection protocol, so PRIMARY stays
/// process-local as in GTK3 / GNU `pgtkselect.c` on the same compositor.
#[test]
fn clipboard_weston_primary_round_trips_process_locally() {
    const OWN: &str = "neomacs-own-primary";

    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::bounded("gui-clip-own-weston-primary")
        .expect("create owned short-path GUI scratch");
    let weston = start_nested_weston(&artifacts);

    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clip-own-weston-primary-neo")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        &weston.env,
        neo_binary(&root),
        &ProbeEnv {
            mode: "review-primary-own",
            probe_file: None,
            expect_external_read: false,
            publish_ready: None,
            publish_done: None,
        },
    );

    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-PRIMARY-OWN "),
        format!(
            "CLIPBOARD-951 REVIEW-PRIMARY-OWN {}",
            expected_elisp_char_list(OWN)
        ),
        "process-local PRIMARY must round-trip its store: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-PRIMARY-OWNER "),
        "CLIPBOARD-951 REVIEW-PRIMARY-OWNER t",
        "process-local PRIMARY must report this process as the owner: {records:#?}"
    );
}

/// One nested Weston session under a private Xvfb, focused on its kiosk
/// window, with the Wayland env to hand to Neomacs.
struct NestedWeston {
    _xvfb: neomacs_infra::display::DisplaySession,
    _weston: WestonChild,
    socket: PathBuf,
    env: Vec<(String, String)>,
}

fn start_nested_weston(artifacts: &Path) -> NestedWeston {
    fs::create_dir_all(artifacts).unwrap();
    fs::set_permissions(artifacts, fs::Permissions::from_mode(0o700)).unwrap();
    let runtime_dir = artifacts.to_string_lossy().into_owned();

    let xvfb = neomacs_infra::display::start_local_xvfb_with_size(artifacts, 1280, 800)
        .expect("start private local Xvfb for nested Weston");
    let weston_log_path = artifacts.join("weston.log");
    let weston_log = fs::File::create(&weston_log_path).unwrap();
    let mut weston = WestonChild(
        Command::new(std::env::var_os("NEOMACS_GUI_WESTON").unwrap_or_else(|| "weston".into()))
            .args([
                "--backend=x11",
                "--renderer=pixman",
                "--shell=kiosk-shell.so",
                "--no-config",
                "--width=1000",
                "--height=700",
                "--socket=clipboard-weston",
            ])
            .envs(xvfb.env().iter().map(|(k, v)| (k, v)))
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env_remove("WAYLAND_DISPLAY")
            .stdout(weston_log.try_clone().unwrap())
            .stderr(weston_log)
            .spawn()
            .expect("install Weston with X11 backend and kiosk shell"),
    );

    let socket = artifacts.join("clipboard-weston");
    let cap = HangCap::new(Duration::from_secs(10));
    while !socket.exists() {
        if let Some(status) = weston.0.try_wait().unwrap() {
            panic!(
                "weston exited before creating socket ({status}): {}",
                fs::read_to_string(&weston_log_path).unwrap_or_default()
            );
        }
        cap.assert_not_expired("waiting for nested Weston socket");
        thread::sleep(Duration::from_millis(25));
    }

    let window_id = {
        let cap = HangCap::new(Duration::from_secs(10));
        loop {
            if let Some(id) = fs::read_to_string(&weston_log_path)
                .unwrap_or_default()
                .lines()
                .find_map(|line| {
                    line.split_once("window id ")
                        .map(|(_, id)| id.trim().to_owned())
                })
            {
                break id;
            }
            cap.assert_not_expired("waiting for Weston X11 window id");
            thread::sleep(Duration::from_millis(25));
        }
    };

    let focus_output = Command::new("xdotool")
        .args(["windowfocus", &window_id])
        .envs(xvfb.env().iter().map(|(k, v)| (k, v)))
        .output()
        .expect("install xdotool");
    assert!(
        focus_output.status.success(),
        "xdotool windowfocus {window_id}: {}",
        String::from_utf8_lossy(&focus_output.stderr)
    );
    wait_for_seat_keyboard_capability(&socket);

    NestedWeston {
        _xvfb: xvfb,
        _weston: weston,
        socket,
        env: vec![
            ("XDG_RUNTIME_DIR".to_owned(), runtime_dir),
            ("WAYLAND_DISPLAY".to_owned(), "clipboard-weston".to_owned()),
        ],
    }
}

/// F1: a store the compositor silently rejects must settle back to the
/// accepted source, so a later foreign takeover is visible.
#[test]
fn clipboard_weston_rejected_same_serial_store_then_foreign_takeover() {
    const FOREIGN: &[u8] = b"weston-second-selection";

    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::bounded("gui-clip-rej-weston")
        .expect("create owned short-path GUI scratch");
    let weston = start_nested_weston(&artifacts);

    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clip-rej-weston-neo")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let ready = neo_scratch.join("own.ready");
    let go = neo_scratch.join("foreign.go");
    let socket_for_owner = weston.socket.clone();
    let (ready_t, go_t) = (ready.clone(), go.clone());
    let owner_thread = thread::spawn(move || {
        wait_for_file(&ready_t, "waiting for Neomacs rejected-store probe");
        let owner = WestonExternalOwner::start(socket_for_owner, FOREIGN);
        owner.unmap_surface();
        fs::write(&go_t, b"go\n").expect("signal foreign takeover");
        owner
    });

    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        &weston.env,
        neo_binary(&root),
        &ProbeEnv {
            mode: "review-rejected-then-foreign",
            probe_file: None,
            expect_external_read: false,
            publish_ready: Some(&ready),
            publish_done: Some(&go),
        },
    );
    let _owner = owner_thread.join().expect("foreign Weston owner thread");

    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-REJ-OWN "),
        "CLIPBOARD-951 REVIEW-REJ-OWN \"neomacs-second\"",
        "the silently rejected second store must settle back to the accepted text: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-REJ-AFTER-FOREIGN "),
        "CLIPBOARD-951 REVIEW-REJ-AFTER-FOREIGN \"weston-second-selection\"",
        "after a foreign takeover Neomacs must not keep serving a never-accepted candidate: {records:#?}"
    );
}

/// M2/F6: a reader that stops draining must not block the display thread or a
/// later own read, and the idle watchdog must drop the writer.
#[test]
fn clipboard_sway_stalled_external_reader_does_not_block_display() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-clip-stall-sway")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let (sway, socket, _keyboard) = start_own_takeover_sway(&artifacts);
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clip-stall-sway-probe")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let ready = neo_scratch.join("own.ready");
    let go = neo_scratch.join("stall.go");
    let dropped = PathBuf::from(format!("{}.dropped", go.display()));
    let (ready_t, go_t, dropped_t, socket_t) = (ready.clone(), go.clone(), dropped, socket.clone());
    let stall_thread = thread::spawn(move || {
        wait_for_file(&ready_t, "waiting for Neomacs 2 MiB store");
        let conn = Connection::from_socket(UnixStream::connect(&socket_t).unwrap()).unwrap();
        let (globals, mut queue): (_, wayland_client::EventQueue<WlExternalState>) =
            wayland_client::globals::registry_queue_init(&conn).unwrap();
        let qh = queue.handle();
        let seat: wayland_client::protocol::wl_seat::WlSeat =
            globals.bind(&qh, 1..=5, ()).expect("bind wl_seat");
        let mut state = WlExternalState {
            payload: b"",
            ext_offers: Vec::new(),
            ext_selection: None,
            ext_primary: None,
            wlr_offers: Vec::new(),
            wlr_selection: None,
            wlr_primary: None,
            cancelled: false,
        };
        let finish_stalled_reader = |reader: std::io::PipeReader| {
            // The pipe becoming readable is the receipt that Neomacs received
            // the send request and filled the buffer, so the reader is stalled.
            wait_for_pipe_readable(
                reader.as_fd(),
                &HangCap::from_secs(20),
                "Neomacs never started the stalled transfer",
            );
            fs::write(&go_t, b"go\n").expect("signal stall");
            // Keep the read end open until Neomacs's writer idle deadline drops
            // the writer; the pipe then reports HUP. The probe holds its process
            // alive until this receipt, so HUP cannot come from process exit.
            wait_for_pipe_writer_closed(
                reader.as_fd(),
                &HangCap::from_secs(30),
                "Neomacs never dropped the idle stalled-transfer writer",
            );
            fs::write(&dropped_t, b"dropped\n").expect("signal writer drop");
            drop(reader);
        };
        // Ubuntu 24.04 CI ships Sway 1.9 (wlr-data-control only); newer Sway
        // advertises ext-data-control. Bind whichever protocol the compositor
        // actually offers, like the owner helper above.
        enum StalledDataControl {
            Ext {
                    _manager: ext_data_control_manager_v1::ExtDataControlManagerV1,
                    _device: wayland_protocols::ext::data_control::v1::client::ext_data_control_device_v1::ExtDataControlDeviceV1,
                    offer: wayland_protocols::ext::data_control::v1::client::ext_data_control_offer_v1::ExtDataControlOfferV1,
                },
                Wlr {
                    _manager: zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
                    _device: wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
                    offer: wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
                },
            }
        impl StalledDataControl {
            fn receive(&self, mime: String, fd: std::os::fd::BorrowedFd<'_>) {
                match self {
                    Self::Ext { offer, .. } => offer.receive(mime, fd),
                    Self::Wlr { offer, .. } => offer.receive(mime, fd),
                }
            }
        }
        let handle = match globals
            .bind::<ext_data_control_manager_v1::ExtDataControlManagerV1, _, _>(&qh, 1..=1, ())
        {
            Ok(manager) => {
                let device = manager.get_data_device(&seat, &qh, ());
                queue.roundtrip(&mut state).unwrap();
                let offer = state
                    .ext_selection
                    .clone()
                    .expect("Neomacs selection offer");
                StalledDataControl::Ext {
                    _manager: manager,
                    _device: device,
                    offer,
                }
            }
            Err(_) => {
                let manager: zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 =
                    globals.bind(&qh, 1..=2, ()).expect(
                        "compositor must advertise ext-data-control-v1 or zwlr-data-control-v1",
                    );
                let device = manager.get_data_device(&seat, &qh, ());
                queue.roundtrip(&mut state).unwrap();
                let offer = state
                    .wlr_selection
                    .clone()
                    .expect("Neomacs selection offer");
                StalledDataControl::Wlr {
                    _manager: manager,
                    _device: device,
                    offer,
                }
            }
        };
        let (reader, writer) = std::io::pipe().unwrap();
        handle.receive("text/plain;charset=utf-8".to_owned(), writer.as_fd());
        drop(writer);
        conn.flush().unwrap();
        finish_stalled_reader(reader);
        drop(handle);
        conn
    });
    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        sway.env(),
        neo_binary(&root),
        &ProbeEnv {
            mode: "review-stalled-reader",
            probe_file: None,
            expect_external_read: false,
            publish_ready: Some(&ready),
            publish_done: Some(&go),
        },
    );
    let _keep = stall_thread.join().expect("stall thread");
    let read = find_record(&records, "CLIPBOARD-951 REVIEW-STALL-READ ");
    let mut parts = read.rsplitn(2, ' ');
    let ms: u64 = parts.next().unwrap().parse().unwrap();
    assert!(
        read.contains(" 2097152 "),
        "own read during a stalled paste must succeed: {records:#?}"
    );
    assert!(
        ms < 1000,
        "own read took {ms} ms during a stalled paste: {records:#?}"
    );
}

/// F2: an owned disown while unfocused must release the source and clear the
/// local value, as GNU `pgtk-disown-selection-internal` does without focus.
///
/// Weston 16 also runs a built-in clipboard manager (see the assertions for
/// `libweston/clipboard.c`), so the compositor keeps serving what it cached
/// while Neomacs owned the selection. The row therefore checks ownership and
/// local state, not that the compositor selection becomes empty.
#[test]
fn clipboard_weston_disown_while_unfocused_clears_local_text() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::bounded("gui-clip-disown-weston")
        .expect("create owned short-path GUI scratch");
    let weston = start_nested_weston(&artifacts);

    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clip-disown-weston-neo")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let ready = neo_scratch.join("own.ready");
    let go = neo_scratch.join("focus.go");
    let disowned = PathBuf::from(format!("{}.disowned", ready.display()));
    let socket_for_owner = weston.socket.clone();
    let (ready_t, go_t, disowned_t) = (ready.clone(), go.clone(), disowned.clone());
    let owner_thread = thread::spawn(move || {
        wait_for_file(&ready_t, "waiting for Neomacs own store");
        // Mapping the owner window takes keyboard focus away from Neomacs
        // without claiming CLIPBOARD, so Neomacs's own source stays live.
        let owner = WestonExternalOwner::start_focus_only(socket_for_owner);
        fs::write(&go_t, b"go\n").expect("signal focus takeover");
        wait_for_file(&disowned_t, "waiting for Neomacs unfocused disown");
        owner.unmap_surface();
        owner
    });

    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        &weston.env,
        neo_binary(&root),
        &ProbeEnv {
            mode: "review-disown-unfocused",
            probe_file: None,
            expect_external_read: false,
            publish_ready: Some(&ready),
            publish_done: Some(&go),
        },
    );
    let owner = owner_thread.join().expect("focus owner thread");

    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-DISOWN-OWN "),
        "CLIPBOARD-951 REVIEW-DISOWN-OWN \"neomacs-own-kill\"",
        "the store before the focus change must be readable: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-DISOWN-FOCUS "),
        "CLIPBOARD-951 REVIEW-DISOWN-FOCUS nil",
        "the disown must run while unfocused: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-DISOWN-REPLY "),
        "CLIPBOARD-951 REVIEW-DISOWN-REPLY nil",
        "an unfocused disown must not signal: {records:#?}"
    );
    // F2 part 1: the local value is gone immediately. Before the fix the
    // unfocused read still answered from this process's own source token.
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-DISOWN-DURING "),
        "CLIPBOARD-951 REVIEW-DISOWN-DURING nil",
        "an unfocused disown must clear the local value immediately: {records:#?}"
    );
    // F2 part 2: our wl_data_source is destroyed, so a later read is a
    // foreign transfer, not this process's own (untagged) value.
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-DISOWN-AFTER-RAW "),
        "CLIPBOARD-951 REVIEW-DISOWN-AFTER-RAW UTF8_STRING 16",
        "a post-disown read must be a foreign transfer: {records:#?}"
    );
    // The focus-only owner still sees the seat selection. Weston 16's
    // built-in clipboard manager (`libweston/clipboard.c`, created from
    // `weston_seat_init`) caches every accepted source and, when the owner
    // destroys it, re-publishes that cache with only the source's first
    // MIME. Our private marker MIME is therefore the observable that proves
    // Neomacs released its source: after the disown the compositor's current
    // offer must no longer contain it.
    let offers = owner.offer_mimes();
    let is_own_source = |mimes: &[String]| {
        mimes
            .iter()
            .any(|mime| mime.starts_with("application/x-neomacs-selection-owner-"))
    };
    assert!(
        offers.iter().any(|mimes| is_own_source(mimes)),
        "the focused owner must first see Neomacs's own source: {offers:#?}"
    );
    let current = offers
        .last()
        .expect("the focus owner saw a selection offer");
    assert!(
        !is_own_source(current),
        "an unfocused disown must destroy Neomacs's wl_data_source; \
         the compositor still offers it: {offers:#?}"
    );
    // Weston's manager re-serves the text it cached while Neomacs owned the
    // selection, so the compositor-visible value survives the disown. That
    // is compositor policy; GNU Emacs on the same compositor reads the same
    // text. The row pins it so a manager change is noticed.
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-DISOWN-AFTER "),
        "CLIPBOARD-951 REVIEW-DISOWN-AFTER \"neomacs-own-kill\"",
        "Weston's clipboard manager re-publishes its cached copy: {records:#?}"
    );
}

/// R4-2: a burst of stores under one input serial must serve the newest kill.
///
/// Weston rejects every store after the first (non-newer serial), but the
/// compositor keeps the first source. GNU keeps one local value per selection
/// (`pgtkselect.c:176-200`, `:1644-1655`) and the fork's live source serves
/// that value, so the read and `gui-selection-value` must report the last kill
/// verbatim, with its CRs, not the first kill decoded as foreign bytes.
#[test]
fn clipboard_weston_burst_same_serial_stores_serve_latest() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::bounded("gui-clip-burst-weston")
        .expect("create owned short-path GUI scratch");
    let weston = start_nested_weston(&artifacts);
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clip-burst-weston-neo")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();

    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        &weston.env,
        neo_binary(&root),
        &ProbeEnv {
            mode: "r4-burst",
            probe_file: None,
            expect_external_read: false,
            publish_ready: None,
            publish_done: None,
        },
    );

    // "burst-9\r\nx", the kill the user made last, verbatim.
    const LAST_KILL: &str = "CLIPBOARD-951 R4BURST-GET (98 117 114 115 116 45 57 13 10 120)";
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 R4BURST-GET "),
        LAST_KILL,
        "an own read after a same-serial burst must be the newest kill: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 R4BURST-CURRENT-KILL "),
        "CLIPBOARD-951 R4BURST-CURRENT-KILL (98 117 114 115 116 45 57 13 10 120)",
        "the kill ring must hold the newest kill: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 R4BURST-SELVAL "),
        "CLIPBOARD-951 R4BURST-SELVAL nil",
        "gui-selection-value must not report the killed text as new clipboard text: {records:#?}"
    );
}

/// R4-1: a store the compositor silently rejects while no source of ours is
/// live must not leave this process owning the selection.
///
/// Sway rejects a store whose serial is older than the foreign owner's, and
/// the runtime must read the foreign text both immediately and after a second
/// foreign copy.
#[test]
fn clipboard_sway_dc_takeover_then_older_store_reads_foreign() {
    let root = neomacs_infra::workspace_root();
    let artifacts =
        neomacs_test_env::TestScratchDir::new("gui-clip-r4dc").expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let (sway, socket, _keyboard) = start_own_takeover_sway(&artifacts);
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clip-r4dc-probe")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let ready = neo_scratch.join("own.ready");
    let go = neo_scratch.join("foreign.go");
    let late = PathBuf::from(format!("{}.late", ready.display()));
    let go2 = PathBuf::from(format!("{}.2", go.display()));
    let (ready_t, go_t, late_t, go2_t, socket_t) = (
        ready.clone(),
        go.clone(),
        late.clone(),
        go2.clone(),
        socket.clone(),
    );
    let owner_thread = thread::spawn(move || {
        wait_for_file(&ready_t, "r4: waiting for Neomacs first store");
        let owner1 = WaylandExternalOwner::start(
            socket_t.clone(),
            b"sway-foreign-1",
            DataControlProtocol::Auto,
            DataControlSelection::Clipboard,
        );
        fs::write(&go_t, b"go\n").unwrap();
        wait_for_file(&late_t, "r4: waiting for Neomacs late store");
        let ext = wayland_read_external_clipboard(&socket_t, DataControlProtocol::Auto);
        let owner2 = WaylandExternalOwner::start(
            socket_t,
            b"sway-foreign-2",
            DataControlProtocol::Auto,
            DataControlSelection::Clipboard,
        );
        fs::write(&go2_t, b"go\n").unwrap();
        (owner1, owner2, ext)
    });
    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        sway.env(),
        neo_binary(&root),
        &ProbeEnv {
            mode: "r4-dc-late-store",
            probe_file: None,
            expect_external_read: false,
            publish_ready: Some(&ready),
            publish_done: Some(&go),
        },
    );
    let (_o1, _o2, ext) = owner_thread.join().expect("owner thread");
    assert_eq!(
        String::from_utf8_lossy(&ext),
        "sway-foreign-1",
        "the compositor must still serve the foreign selection after the rejected late store"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 R4DC-LATE-OWN "),
        "CLIPBOARD-951 R4DC-LATE-OWN \"sway-foreign-1\"",
        "a store the compositor rejected must not be reported as owned: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 R4DC-LATE-OWNER-P "),
        "CLIPBOARD-951 R4DC-LATE-OWNER-P nil",
        "a rejected store leaves no ownership: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 R4DC-AFTER-FOREIGN2 "),
        "CLIPBOARD-951 R4DC-AFTER-FOREIGN2 \"sway-foreign-2\"",
        "after a second foreign copy Neomacs must read the new foreign text: {records:#?}"
    );
}

/// R4-3/F2 on Sway, which has no clipboard persistence: an owned unfocused
/// disown must release the source and clear the local value, so the compositor
/// has no selection afterwards and the refocused read is nil.
#[test]
fn clipboard_sway_unfocused_disown_clears_selection() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-clip-disown-sway")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let (sway, socket, _keyboard) = start_own_takeover_sway(&artifacts);
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clip-disown-sway-neo")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let ready = neo_scratch.join("own.ready");
    let go = neo_scratch.join("focus.go");
    let disowned = PathBuf::from(format!("{}.disowned", ready.display()));
    let (ready_t, go_t, disowned_t, socket_for_owner) =
        (ready.clone(), go.clone(), disowned.clone(), socket.clone());
    let owner_thread = thread::spawn(move || {
        wait_for_file(&ready_t, "waiting for Neomacs own store");
        // Map a focused toplevel on Sway without claiming CLIPBOARD.
        let owner = WestonExternalOwner::start_focus_only(socket_for_owner.clone());
        fs::write(&go_t, b"go\n").expect("signal focus takeover");
        wait_for_file(&disowned_t, "waiting for Neomacs unfocused disown");
        // The released selection must be gone from the compositor.
        let present = wayland_external_selection_present(&socket_for_owner);
        owner.unmap_surface();
        (owner, present)
    });
    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        sway.env(),
        neo_binary(&root),
        &ProbeEnv {
            mode: "review-disown-unfocused",
            probe_file: None,
            expect_external_read: false,
            publish_ready: Some(&ready),
            publish_done: Some(&go),
        },
    );
    let (_owner, present) = owner_thread.join().expect("focus owner thread");
    assert!(
        !present,
        "an unfocused disown must leave no CLIPBOARD selection on the compositor"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-DISOWN-FOCUS "),
        "CLIPBOARD-951 REVIEW-DISOWN-FOCUS nil",
        "the disown must run while unfocused: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-DISOWN-DURING "),
        "CLIPBOARD-951 REVIEW-DISOWN-DURING nil",
        "an unfocused disown must clear the local value immediately: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-DISOWN-AFTER-RAW "),
        "CLIPBOARD-951 REVIEW-DISOWN-AFTER-RAW nil no-string",
        "after a Sway unfocused disown no value may survive: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 REVIEW-DISOWN-AFTER "),
        "CLIPBOARD-951 REVIEW-DISOWN-AFTER nil",
        "after a Sway unfocused disown the refocused read must be nil: {records:#?}"
    );
}

/// A store whose sync completes after focus moved must stay undecided, and a
/// A focused store followed by focus loss to another toplevel and a foreign
/// selection takeover must clear local ownership and read the foreign value.
/// (The narrower race where focus leaves before the store's `wl_display.sync`
/// completes is tested deterministically by the fork unit row
/// `focus_changed_candidate_stays_undecided_and_settles_on_focus_return`.)
#[test]
fn clipboard_sway_focus_loss_and_foreign_takeover_clears_ownership() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-clip-early-sway")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let (sway, socket, _keyboard) = start_own_takeover_sway(&artifacts);
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-clip-early-sway-probe")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&neo_scratch).unwrap();
    let ready = neo_scratch.join("own.ready");
    let go = neo_scratch.join("focus.go");
    let go2 = PathBuf::from(format!("{}.2", go.display()));
    let focus_lost = PathBuf::from(format!("{}.focus-lost", go.display()));
    let (ready_t, go_t, go2_t, focus_lost_t, socket_t) = (
        ready.clone(),
        go.clone(),
        go2.clone(),
        focus_lost,
        socket.clone(),
    );
    let owner_thread = thread::spawn(move || {
        wait_for_file(&ready_t, "waiting for Neomacs early store");
        // Take focus before the store's sync can settle.
        let focus_owner = WestonExternalOwner::start_focus_only(socket_t.clone());
        fs::write(&go_t, b"go\n").expect("signal focus takeover");
        // The probe publishes this receipt only after it observes the focus
        // loss, so the foreign takeover below is ordered after Neomacs has
        // processed the focus change.
        wait_for_file(&focus_lost_t, "waiting for Neomacs focus loss");
        let foreign = WaylandExternalOwner::start(
            socket_t,
            b"foreign-early",
            DataControlProtocol::Auto,
            DataControlSelection::Clipboard,
        );
        // `start` returns after the owner's set_selection round-trip, so the
        // compositor already holds the foreign selection before the unmap
        // below can return focus: no settle is needed.
        fs::write(&go2_t, b"go\n").expect("signal foreign copy");
        focus_owner.unmap_surface();
        (focus_owner, foreign)
    });
    let records = run_probe(
        &root,
        &neo_scratch,
        GuiBackend::LinuxWayland,
        sway.env(),
        neo_binary(&root),
        &ProbeEnv {
            mode: "r5-focus-lost-before-sync",
            probe_file: None,
            expect_external_read: false,
            publish_ready: Some(&ready),
            publish_done: Some(&go),
        },
    );
    let (_focus_owner, _foreign) = owner_thread.join().expect("owner thread");
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 R5FL-FOCUS "),
        "CLIPBOARD-951 R5FL-FOCUS t",
        "the read must run after focus returned: {records:#?}"
    );
    assert_eq!(
        find_record(&records, "CLIPBOARD-951 R5FL-GET "),
        "CLIPBOARD-951 R5FL-GET \"foreign-early\"",
        "a store whose sync crossed a focus change must not outlive a foreign owner: {records:#?}"
    );
}
