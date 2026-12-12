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
        unix::net::UnixStream,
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
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop, event_created_child,
    globals::{BindError, GlobalListContents, registry_queue_init},
    protocol::{wl_registry, wl_seat},
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1,
    ext_data_control_source_v1,
};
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
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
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

#[derive(Default)]
struct WlOfferMimes(Mutex<Vec<String>>);

struct WlExternalState {
    payload: &'static [u8],
    ext_offers: Vec<ext_data_control_offer_v1::ExtDataControlOfferV1>,
    ext_selection: Option<ext_data_control_offer_v1::ExtDataControlOfferV1>,
    wlr_offers: Vec<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1>,
    wlr_selection: Option<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1>,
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
            _ => {}
        }
    }

    event_created_child!(
        WlExternalState,
        ext_data_control_device_v1::ExtDataControlDeviceV1,
        [
            ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE =>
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
            _ => {}
        }
    }

    event_created_child!(
        WlExternalState,
        zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        [
            zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE =>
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
    fn start(socket: PathBuf, payload: &'static [u8], protocol: DataControlProtocol) -> Self {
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
                    device.set_selection(Some(&source));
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
                    device.set_selection(Some(&source));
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
                wlr_offers: Vec::new(),
                wlr_selection: None,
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
    let conn = Connection::from_socket(UnixStream::connect(socket).unwrap()).unwrap();
    let (globals, mut queue): (_, EventQueue<WlExternalState>) =
        registry_queue_init(&conn).unwrap();
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=5, ()).expect("bind wl_seat");
    let mut state = WlExternalState {
        payload: b"",
        ext_offers: Vec::new(),
        ext_selection: None,
        wlr_offers: Vec::new(),
        wlr_selection: None,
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
            let chosen = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
                .into_iter()
                .find(|m| mimes.iter().any(|offered| offered == m))
                .unwrap_or_else(|| panic!("no text MIME in Neomacs Wayland offer: {mimes:?}"));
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
            let chosen = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
                .into_iter()
                .find(|m| mimes.iter().any(|offered| offered == m))
                .unwrap_or_else(|| panic!("no text MIME in Neomacs Wayland offer: {mimes:?}"));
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
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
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
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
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
            let _ext_owner = WaylandExternalOwner::start(socket.clone(), payload, *protocol);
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
