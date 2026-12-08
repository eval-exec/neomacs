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

// ---------------------------------------------------------------------------
// Native x11rb X11 selection-owner oracle helpers & attested GNU 31.1 row
// ---------------------------------------------------------------------------

fn run_x11_sel_probe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    session_env: &[(String, String)],
    binary: PathBuf,
    mode: &str,
    ready: Option<&Path>,
    done: Option<&Path>,
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/x11-selection-owner-probe.el");
    let result_path = artifacts.join("x11-sel-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        artifacts,
        GuiScenario::new(&format!("x11-sel-{mode}"), &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_env("NEOMACS_COMMIT_RESULT_FILE", result_path.to_string_lossy())
    .with_env("NEOMACS_X11_SEL_MODE", mode);

    if let Some(path) = ready {
        plan = plan.with_env("NEOMACS_X11_SEL_READY", path.to_string_lossy());
    }
    if let Some(path) = done {
        plan = plan.with_env("NEOMACS_X11_SEL_DONE", path.to_string_lossy());
    }
    for (key, value) in session_env {
        plan = plan.with_env(key.clone(), value.clone());
    }

    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .expect("run x11-selection-owner-probe");
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "x11-selection-owner-probe ({mode}) failed: {result:#?}"
    );
    let content = fs::read_to_string(&result_path).expect("read x11-sel-result.txt");
    let records: Vec<String> = content.lines().map(str::to_owned).collect();
    assert!(
        records.iter().any(|line| line == "X11-SEL-PASS"),
        "x11-selection-owner-probe ({mode}) did not pass:\n{content}"
    );
    records
}

/// Read CLIPBOARD (`UTF8_STRING`) over X11 using `x11-dl`, supporting both
/// single-shot and `INCR` transfers and reporting `(bytes, used_incr)`.
fn x11_read_clipboard_with_incr(display_name: &str) -> (Vec<u8>, bool) {
    let display_c = CString::new(display_name).expect("valid DISPLAY");
    let xlib = xlib::Xlib::open().expect("open Xlib");
    let cap = HangCap::new(Duration::from_secs(15));
    // SAFETY: short-lived Display opened, used, and closed on this thread.
    unsafe {
        let dpy = (xlib.XOpenDisplay)(display_c.as_ptr());
        assert!(!dpy.is_null(), "XOpenDisplay failed for {display_name}");
        let root = (xlib.XDefaultRootWindow)(dpy);
        let win = (xlib.XCreateSimpleWindow)(dpy, root, 0, 0, 1, 1, 0, 0, 0);
        (xlib.XSelectInput)(dpy, win, xlib::PropertyChangeMask);
        let atom = |name: &CStr| (xlib.XInternAtom)(dpy, name.as_ptr(), 0);
        let clipboard = atom(c"CLIPBOARD");
        let utf8_string = atom(c"UTF8_STRING");
        let incr = atom(c"INCR");
        let prop = atom(c"NEOMACS_EXT_INCR_READ");

        (xlib.XConvertSelection)(dpy, clipboard, utf8_string, prop, win, xlib::CurrentTime);
        (xlib.XFlush)(dpy);

        let conn_fd = (xlib.XConnectionNumber)(dpy);
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 50_000_000,
        };
        let mut reading_incr = false;
        let mut assembled = Vec::new();

        loop {
            cap.assert_not_expired("waiting for X11 CLIPBOARD (with INCR) reply");
            while (xlib.XPending)(dpy) > 0 {
                let mut ev: xlib::XEvent = std::mem::zeroed();
                (xlib.XNextEvent)(dpy, &mut ev);
                if !reading_incr && ev.get_type() == xlib::SelectionNotify {
                    let sel = ev.selection;
                    assert_ne!(sel.property, 0, "owner declined UTF8_STRING CLIPBOARD");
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
                    if actual_type == incr {
                        if !data.is_null() {
                            (xlib.XFree)(data.cast());
                        }
                        reading_incr = true;
                        (xlib.XFlush)(dpy);
                    } else {
                        assert_eq!(actual_format, 8);
                        let bytes = if data.is_null() {
                            Vec::new()
                        } else {
                            let s = std::slice::from_raw_parts(data, nitems as usize).to_vec();
                            (xlib.XFree)(data.cast());
                            s
                        };
                        (xlib.XDestroyWindow)(dpy, win);
                        (xlib.XCloseDisplay)(dpy);
                        return (bytes, false);
                    }
                } else if reading_incr
                    && ev.get_type() == xlib::PropertyNotify
                    && ev.property.atom == prop
                    && ev.property.state == xlib::PropertyNewValue
                {
                    let mut actual_type: xlib::Atom = 0;
                    let mut actual_format: c_int = 0;
                    let mut nitems: c_ulong = 0;
                    let mut bytes_after: c_ulong = 0;
                    let mut data: *mut c_uchar = ptr::null_mut();
                    let status = (xlib.XGetWindowProperty)(
                        dpy,
                        win,
                        prop,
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
                    if nitems == 0 {
                        if !data.is_null() {
                            (xlib.XFree)(data.cast());
                        }
                        (xlib.XDestroyWindow)(dpy, win);
                        (xlib.XCloseDisplay)(dpy);
                        return (assembled, true);
                    }
                    assert_eq!(actual_format, 8);
                    assembled.extend_from_slice(std::slice::from_raw_parts(data, nitems as usize));
                    if !data.is_null() {
                        (xlib.XFree)(data.cast());
                    }
                    (xlib.XFlush)(dpy);
                }
            }
            let borrowed = BorrowedFd::borrow_raw(conn_fd);
            let mut fds = [PollFd::new(&borrowed, PollFlags::IN)];
            let _ = poll(&mut fds, Some(&timeout));
        }
    }
}

/// External X11 owner serving both CLIPBOARD (optional legacy STRING-only or
/// explicit chunked INCR) and optionally PRIMARY.
struct X11CustomPeer {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

#[derive(Clone)]
enum X11PeerMode {
    /// Own both CLIPBOARD and PRIMARY with simple UTF8_STRING / STRING replies.
    TakeBoth { clip: Vec<u8>, primary: Vec<u8> },
    /// Own CLIPBOARD as legacy STRING-only (declining UTF8_STRING / TEXT) and
    /// own PRIMARY with `primary`.
    LegacyStringClipAndPrimary {
        clip_string: Vec<u8>,
        primary: Vec<u8>,
    },
    /// Own CLIPBOARD and serve `payload` explicitly via 32 KiB `INCR` chunks.
    IncrClipboard {
        payload: Vec<u8>,
        chunk_bytes: usize,
    },
    /// Own CLIPBOARD; on receiving a CLIPBOARD request, first fetch the
    /// requestor's PRIMARY via `XConvertSelection(PRIMARY, UTF8_STRING)`,
    /// prepend `"peer-saw:"`, and then answer CLIPBOARD (no deadlock test).
    ReentrantClipboardFromPrimary,
}

impl X11CustomPeer {
    fn start(display_name: &str, mode: X11PeerMode) -> Self {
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
            // SAFETY: thread-private Display opened and closed on this thread.
            unsafe {
                let dpy = (xlib.XOpenDisplay)(display_c.as_ptr());
                if dpy.is_null() {
                    let _ = ready_tx.send(Err("XOpenDisplay returned null".to_owned()));
                    return;
                }
                let root = (xlib.XDefaultRootWindow)(dpy);
                let win = (xlib.XCreateSimpleWindow)(dpy, root, 0, 0, 1, 1, 0, 0, 0);
                (xlib.XSelectInput)(dpy, win, xlib::PropertyChangeMask);
                let atom = |name: &CStr| (xlib.XInternAtom)(dpy, name.as_ptr(), 0);
                let clipboard = atom(c"CLIPBOARD");
                let primary = xlib::XA_PRIMARY;
                let targets = atom(c"TARGETS");
                let utf8_string = atom(c"UTF8_STRING");
                let xa_string = xlib::XA_STRING;
                let xa_atom = xlib::XA_ATOM;
                let incr = atom(c"INCR");
                let nested_prop = atom(c"NEOMACS_REENTRANT_PRIM_PROP");

                match &mode {
                    X11PeerMode::TakeBoth { .. }
                    | X11PeerMode::LegacyStringClipAndPrimary { .. } => {
                        (xlib.XSetSelectionOwner)(dpy, clipboard, win, xlib::CurrentTime);
                        (xlib.XSetSelectionOwner)(dpy, primary, win, xlib::CurrentTime);
                    }
                    X11PeerMode::IncrClipboard { .. }
                    | X11PeerMode::ReentrantClipboardFromPrimary => {
                        (xlib.XSetSelectionOwner)(dpy, clipboard, win, xlib::CurrentTime);
                    }
                }
                (xlib.XFlush)(dpy);
                let _ = ready_tx.send(Ok(()));

                struct PeerIncr {
                    requestor: xlib::Window,
                    property: xlib::Atom,
                    reply_type: xlib::Atom,
                    payload: Vec<u8>,
                    offset: usize,
                    chunk_bytes: usize,
                }

                let mut active_incr: Option<PeerIncr> = None;
                let mut pending_reentrant: Option<xlib::XSelectionRequestEvent> = None;

                let conn_fd = (xlib.XConnectionNumber)(dpy);
                let timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: 25_000_000,
                };
                while !stop_thread.load(Ordering::Relaxed) {
                    while (xlib.XPending)(dpy) > 0 {
                        let mut ev: xlib::XEvent = std::mem::zeroed();
                        (xlib.XNextEvent)(dpy, &mut ev);
                        match ev.get_type() {
                            xlib::SelectionRequest => {
                                let req = ev.selection_request;
                                let mut prop = if req.property == 0 {
                                    req.target
                                } else {
                                    req.property
                                };
                                match &mode {
                                    X11PeerMode::TakeBoth {
                                        clip,
                                        primary: prim,
                                    } => {
                                        let bytes = if req.selection == clipboard {
                                            clip
                                        } else {
                                            prim
                                        };
                                        if req.target == targets {
                                            let supported: [c_ulong; 3] =
                                                [targets, utf8_string, xa_string];
                                            (xlib.XChangeProperty)(
                                                dpy,
                                                req.requestor,
                                                prop,
                                                xa_atom,
                                                32,
                                                xlib::PropModeReplace,
                                                supported.as_ptr().cast(),
                                                supported.len() as c_int,
                                            );
                                        } else if req.target == utf8_string
                                            || req.target == xa_string
                                        {
                                            (xlib.XChangeProperty)(
                                                dpy,
                                                req.requestor,
                                                prop,
                                                req.target,
                                                8,
                                                xlib::PropModeReplace,
                                                bytes.as_ptr(),
                                                bytes.len() as c_int,
                                            );
                                        } else {
                                            prop = 0;
                                        }
                                    }
                                    X11PeerMode::LegacyStringClipAndPrimary {
                                        clip_string,
                                        primary: prim,
                                    } => {
                                        if req.selection == clipboard {
                                            if req.target == targets {
                                                let supported: [c_ulong; 2] = [targets, xa_string];
                                                (xlib.XChangeProperty)(
                                                    dpy,
                                                    req.requestor,
                                                    prop,
                                                    xa_atom,
                                                    32,
                                                    xlib::PropModeReplace,
                                                    supported.as_ptr().cast(),
                                                    supported.len() as c_int,
                                                );
                                            } else if req.target == xa_string {
                                                (xlib.XChangeProperty)(
                                                    dpy,
                                                    req.requestor,
                                                    prop,
                                                    xa_string,
                                                    8,
                                                    xlib::PropModeReplace,
                                                    clip_string.as_ptr(),
                                                    clip_string.len() as c_int,
                                                );
                                            } else {
                                                // Decline UTF8_STRING / TEXT to force legacy STRING.
                                                prop = 0;
                                            }
                                        } else if req.selection == primary {
                                            if req.target == targets {
                                                let supported: [c_ulong; 3] =
                                                    [targets, utf8_string, xa_string];
                                                (xlib.XChangeProperty)(
                                                    dpy,
                                                    req.requestor,
                                                    prop,
                                                    xa_atom,
                                                    32,
                                                    xlib::PropModeReplace,
                                                    supported.as_ptr().cast(),
                                                    supported.len() as c_int,
                                                );
                                            } else if req.target == utf8_string
                                                || req.target == xa_string
                                            {
                                                (xlib.XChangeProperty)(
                                                    dpy,
                                                    req.requestor,
                                                    prop,
                                                    req.target,
                                                    8,
                                                    xlib::PropModeReplace,
                                                    prim.as_ptr(),
                                                    prim.len() as c_int,
                                                );
                                            } else {
                                                prop = 0;
                                            }
                                        } else {
                                            prop = 0;
                                        }
                                    }
                                    X11PeerMode::IncrClipboard {
                                        payload,
                                        chunk_bytes,
                                    } => {
                                        if req.target == targets {
                                            let supported: [c_ulong; 2] = [targets, utf8_string];
                                            (xlib.XChangeProperty)(
                                                dpy,
                                                req.requestor,
                                                prop,
                                                xa_atom,
                                                32,
                                                xlib::PropModeReplace,
                                                supported.as_ptr().cast(),
                                                supported.len() as c_int,
                                            );
                                        } else if req.target == utf8_string {
                                            (xlib.XSelectInput)(
                                                dpy,
                                                req.requestor,
                                                xlib::PropertyChangeMask,
                                            );
                                            let size_hint: c_ulong = payload.len() as c_ulong;
                                            (xlib.XChangeProperty)(
                                                dpy,
                                                req.requestor,
                                                prop,
                                                incr,
                                                32,
                                                xlib::PropModeReplace,
                                                (&size_hint as *const c_ulong).cast(),
                                                1,
                                            );
                                            active_incr = Some(PeerIncr {
                                                requestor: req.requestor,
                                                property: prop,
                                                reply_type: utf8_string,
                                                payload: payload.clone(),
                                                offset: 0,
                                                chunk_bytes: *chunk_bytes,
                                            });
                                        } else {
                                            prop = 0;
                                        }
                                    }
                                    X11PeerMode::ReentrantClipboardFromPrimary => {
                                        if req.target == targets {
                                            let supported: [c_ulong; 2] = [targets, utf8_string];
                                            (xlib.XChangeProperty)(
                                                dpy,
                                                req.requestor,
                                                prop,
                                                xa_atom,
                                                32,
                                                xlib::PropModeReplace,
                                                supported.as_ptr().cast(),
                                                supported.len() as c_int,
                                            );
                                        } else if req.target == utf8_string {
                                            // Hold CLIPBOARD reply until we read Emacs's PRIMARY!
                                            pending_reentrant = Some(req);
                                            (xlib.XConvertSelection)(
                                                dpy,
                                                primary,
                                                utf8_string,
                                                nested_prop,
                                                win,
                                                xlib::CurrentTime,
                                            );
                                            (xlib.XFlush)(dpy);
                                            continue;
                                        } else {
                                            prop = 0;
                                        }
                                    }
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
                            xlib::PropertyNotify => {
                                let pev = ev.property;
                                if pev.state == xlib::PropertyDelete
                                    && let Some(xfer) = active_incr.as_mut()
                                    && pev.window == xfer.requestor
                                    && pev.atom == xfer.property
                                {
                                    if xfer.offset >= xfer.payload.len() {
                                        (xlib.XChangeProperty)(
                                            dpy,
                                            xfer.requestor,
                                            xfer.property,
                                            xfer.reply_type,
                                            8,
                                            xlib::PropModeReplace,
                                            ptr::null(),
                                            0,
                                        );
                                        (xlib.XFlush)(dpy);
                                        active_incr = None;
                                    } else {
                                        let end = (xfer.offset + xfer.chunk_bytes)
                                            .min(xfer.payload.len());
                                        let chunk = &xfer.payload[xfer.offset..end];
                                        (xlib.XChangeProperty)(
                                            dpy,
                                            xfer.requestor,
                                            xfer.property,
                                            xfer.reply_type,
                                            8,
                                            xlib::PropModeReplace,
                                            chunk.as_ptr(),
                                            chunk.len() as c_int,
                                        );
                                        (xlib.XFlush)(dpy);
                                        xfer.offset = end;
                                    }
                                }
                            }
                            xlib::SelectionNotify => {
                                let sev = ev.selection;
                                if sev.requestor == win
                                    && sev.selection == primary
                                    && let Some(req) = pending_reentrant.take()
                                {
                                    let mut actual_type: xlib::Atom = 0;
                                    let mut actual_format: c_int = 0;
                                    let mut nitems: c_ulong = 0;
                                    let mut bytes_after: c_ulong = 0;
                                    let mut data: *mut c_uchar = ptr::null_mut();
                                    let mut reply_bytes = b"peer-saw:".to_vec();
                                    if sev.property != 0 {
                                        let status = (xlib.XGetWindowProperty)(
                                            dpy,
                                            win,
                                            sev.property,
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
                                        if status == xlib::Success as c_int && !data.is_null() {
                                            reply_bytes.extend_from_slice(
                                                std::slice::from_raw_parts(data, nitems as usize),
                                            );
                                            (xlib.XFree)(data.cast());
                                        }
                                    }
                                    let dest = if req.property == 0 {
                                        req.target
                                    } else {
                                        req.property
                                    };
                                    (xlib.XChangeProperty)(
                                        dpy,
                                        req.requestor,
                                        dest,
                                        utf8_string,
                                        8,
                                        xlib::PropModeReplace,
                                        reply_bytes.as_ptr(),
                                        reply_bytes.len() as c_int,
                                    );
                                    let mut notify = xlib::XEvent {
                                        selection: xlib::XSelectionEvent {
                                            type_: xlib::SelectionNotify,
                                            serial: 0,
                                            send_event: 1,
                                            display: req.display,
                                            requestor: req.requestor,
                                            selection: req.selection,
                                            target: req.target,
                                            property: dest,
                                            time: req.time,
                                        },
                                    };
                                    (xlib.XSendEvent)(dpy, req.requestor, 0, 0, &mut notify);
                                    (xlib.XFlush)(dpy);
                                }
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
                Ok(Ok(())) => {
                    return Self {
                        stop,
                        join: Some(join),
                    };
                }
                Ok(Err(err)) => panic!("X11CustomPeer failed: {err}"),
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("X11CustomPeer exited before ready")
                }
                Err(mpsc::TryRecvError::Empty) => {
                    cap.assert_not_expired("waiting for X11CustomPeer startup");
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
}

impl Drop for X11CustomPeer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Attested GNU Emacs 31.1 X11 GUI oracle covering the native `x11rb`
/// selection-owner contract:
/// 1. `x-selection-owner-p` and `x-selection-exists-p` (vacant -> own ->
///    foreign takeover -> re-own -> disown) on both `CLIPBOARD` and `PRIMARY`.
/// 2. Foreign legacy `STRING`-only read tagged by actual type (`STRING`), plus
///    `deactivate-mark` Bug#11772 foreign-PRIMARY guard and own-PRIMARY
///    republishing.
/// 3. Bidirectional `INCR` over a 320 KiB UTF-8 + CRLF payload (> 256 KiB
///    classic X11 max request size).
/// 4. Re-entrant `SelectionRequest(PRIMARY)` served while a foreign
///    `CLIPBOARD` read is in flight (zero deadlock).
#[test]
fn x11_selection_owner_incr_reentrant_and_primary_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = neo_binary(&root);
    let gnu = oracle.executable_path();

    // 1. x-selection-owner-p / x-selection-exists-p across full lifecycle.
    let run_ownership = |tag: &str, bin: PathBuf| -> Vec<String> {
        let scratch = neomacs_test_env::TestScratchDir::new(&format!("gui-x11-sel-own-{tag}"))
            .expect("scratch");
        fs::create_dir_all(&scratch).unwrap();
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&scratch.join("session"))
            .expect("start X11 display");
        set_process_xauthority(&session.env());
        let display_name = session
            .env()
            .iter()
            .find(|(k, _)| k == "DISPLAY")
            .expect("DISPLAY")
            .1
            .clone();
        let ready = scratch.join("takeover.ready");
        let done = scratch.join("takeover.done");
        let ready_t = ready.clone();
        let done_t = done.clone();
        let disp_t = display_name.clone();
        let takeover = thread::spawn(move || {
            wait_for_file(&ready_t, "waiting for Emacs to own CLIPBOARD/PRIMARY");
            let peer = X11CustomPeer::start(
                &disp_t,
                X11PeerMode::TakeBoth {
                    clip: b"foreign-clip".to_vec(),
                    primary: b"foreign-prim".to_vec(),
                },
            );
            fs::write(&done_t, b"done\n").unwrap();
            peer
        });
        let records = run_x11_sel_probe(
            &root,
            &scratch,
            &session.env(),
            bin,
            "ownership",
            Some(&ready),
            Some(&done),
        );
        let _peer = takeover.join().unwrap();
        records
    };
    let gnu_own = run_ownership("gnu", gnu.clone());
    let neo_own = run_ownership("neo", neo.clone());
    assert_eq!(
        neo_own, gnu_own,
        "x-selection-owner-p / x-selection-exists-p must match GNU 31.1"
    );
    assert_eq!(
        find_record(&neo_own, "X11-SEL OWN "),
        "X11-SEL OWN (t t t t)"
    );
    assert_eq!(
        find_record(&neo_own, "X11-SEL FOREIGN "),
        "X11-SEL FOREIGN (nil t nil t)"
    );
    assert_eq!(
        find_record(&neo_own, "X11-SEL DISOWN "),
        "X11-SEL DISOWN (nil nil nil nil)"
    );

    // 2. Foreign legacy STRING-only read + actual-type tag + deactivate-mark PRIMARY flow.
    let run_legacy = |tag: &str, bin: PathBuf| -> Vec<String> {
        let scratch = neomacs_test_env::TestScratchDir::new(&format!("gui-x11-sel-leg-{tag}"))
            .expect("scratch");
        fs::create_dir_all(&scratch).unwrap();
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&scratch.join("session"))
            .expect("start X11 display");
        set_process_xauthority(&session.env());
        let display_name = session
            .env()
            .iter()
            .find(|(k, _)| k == "DISPLAY")
            .expect("DISPLAY")
            .1
            .clone();
        let _peer = X11CustomPeer::start(
            &display_name,
            X11PeerMode::LegacyStringClipAndPrimary {
                clip_string: b"caf\xe9\r\nline\r\n".to_vec(),
                primary: b"foreign-primary".to_vec(),
            },
        );
        run_x11_sel_probe(
            &root,
            &scratch,
            &session.env(),
            bin,
            "legacy-and-primary",
            None,
            None,
        )
    };
    let gnu_leg = run_legacy("gnu", gnu.clone());
    let neo_leg = run_legacy("neo", neo.clone());
    assert_eq!(
        neo_leg, gnu_leg,
        "legacy STRING foreign read + deactivate-mark PRIMARY flow must match GNU 31.1"
    );
    assert_eq!(
        find_record(&neo_leg, "X11-SEL LEGACY-TAG "),
        "X11-SEL LEGACY-TAG STRING"
    );
    assert_eq!(
        find_record(&neo_leg, "X11-SEL PRIMARY-FOREIGN-GUARD "),
        "X11-SEL PRIMARY-FOREIGN-GUARD #(\"foreign-primary\" 0 15 (foreign-selection UTF8_STRING))"
    );
    assert_eq!(
        find_record(&neo_leg, "X11-SEL PRIMARY-OWN-REPUBLISH "),
        "X11-SEL PRIMARY-OWN-REPUBLISH \"new\""
    );

    // 3. Bidirectional INCR with 320 KiB UTF-8 + CRLF payload (> 256 KiB max request size).
    let in_unit = "in-h\u{00e9}llo-0123456789\r\n";
    let in_payload = in_unit
        .repeat((320 * 1024 / in_unit.len()) + 1)
        .into_bytes();
    let out_unit = "out-h\u{00e9}llo-0123456789\r\n";
    let expected_out_payload = out_unit
        .repeat((320 * 1024 / out_unit.len()) + 1)
        .into_bytes();

    let run_incr = |tag: &str, bin: PathBuf| -> (Vec<String>, Vec<u8>, bool) {
        let scratch = neomacs_test_env::TestScratchDir::new(&format!("gui-x11-sel-incr-{tag}"))
            .expect("scratch");
        fs::create_dir_all(&scratch).unwrap();
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&scratch.join("session"))
            .expect("start X11 display");
        set_process_xauthority(&session.env());
        let display_name = session
            .env()
            .iter()
            .find(|(k, _)| k == "DISPLAY")
            .expect("DISPLAY")
            .1
            .clone();
        let ready = scratch.join("incr.ready");
        let done = scratch.join("incr.done");
        let _in_peer = X11CustomPeer::start(
            &display_name,
            X11PeerMode::IncrClipboard {
                payload: in_payload.clone(),
                chunk_bytes: 32 * 1024,
            },
        );
        let ready_t = ready.clone();
        let done_t = done.clone();
        let disp_t = display_name.clone();
        let reader = thread::spawn(move || {
            wait_for_file(&ready_t, "waiting for Emacs to publish 320 KiB CLIPBOARD");
            let (bytes, used_incr) = x11_read_clipboard_with_incr(&disp_t);
            fs::write(&done_t, b"done\n").unwrap();
            (bytes, used_incr)
        });
        let records = run_x11_sel_probe(
            &root,
            &scratch,
            &session.env(),
            bin,
            "incr",
            Some(&ready),
            Some(&done),
        );
        let (out_bytes, used_incr) = reader.join().unwrap();
        (records, out_bytes, used_incr)
    };
    let (gnu_incr, gnu_out_bytes, _gnu_used_incr) = run_incr("gnu", gnu.clone());
    let (neo_incr, neo_out_bytes, neo_used_incr) = run_incr("neo", neo.clone());
    assert_eq!(
        neo_incr, gnu_incr,
        "320 KiB inbound/outbound INCR records must match GNU 31.1"
    );
    assert_eq!(neo_out_bytes, expected_out_payload);
    assert_eq!(gnu_out_bytes, expected_out_payload);
    assert!(
        neo_used_incr,
        "Neomacs must deliver 320 KiB X11 CLIPBOARD payload via INCR"
    );

    // 4. Re-entrant SelectionRequest(PRIMARY) during in-flight foreign CLIPBOARD read.
    let run_reentrant = |tag: &str, bin: PathBuf| -> Vec<String> {
        let scratch = neomacs_test_env::TestScratchDir::new(&format!("gui-x11-sel-reent-{tag}"))
            .expect("scratch");
        fs::create_dir_all(&scratch).unwrap();
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&scratch.join("session"))
            .expect("start X11 display");
        set_process_xauthority(&session.env());
        let display_name = session
            .env()
            .iter()
            .find(|(k, _)| k == "DISPLAY")
            .expect("DISPLAY")
            .1
            .clone();
        let ready = scratch.join("reent.ready");
        let done = scratch.join("reent.done");
        let ready_t = ready.clone();
        let done_t = done.clone();
        let disp_t = display_name.clone();
        let peer_thread = thread::spawn(move || {
            wait_for_file(&ready_t, "waiting for Emacs to own PRIMARY");
            let peer = X11CustomPeer::start(&disp_t, X11PeerMode::ReentrantClipboardFromPrimary);
            fs::write(&done_t, b"done\n").unwrap();
            peer
        });
        let records = run_x11_sel_probe(
            &root,
            &scratch,
            &session.env(),
            bin,
            "reentrant",
            Some(&ready),
            Some(&done),
        );
        let _peer = peer_thread.join().unwrap();
        records
    };
    let gnu_reent = run_reentrant("gnu", gnu);
    let neo_reent = run_reentrant("neo", neo);
    assert_eq!(
        neo_reent, gnu_reent,
        "re-entrant PRIMARY servicing during foreign CLIPBOARD read must match GNU 31.1"
    );
    assert_eq!(
        find_record(&neo_reent, "X11-SEL REENTRANT "),
        format!(
            "X11-SEL REENTRANT {}",
            expected_elisp_char_list("peer-saw:reentrant-prim\n")
        )
    );
}
