//! GH #967: Windows clipboard (`gui-get-selection` / `gui-set-selection`) must
//! normalize foreign CRLF to LF while preserving lone CR and honoring
//! `selection-coding-system` / `next-selection-coding-system`, matching GNU
//! Emacs 31.1 `src/w32select.c` (`a360712c9d272d950d8d8255ef74570f7e90b7d9`).
//!
//! All Windows clipboard cases run sequentially inside one test function so
//! they never race each other on the single desktop-global Win32 clipboard
//! when `native_display` runs under `--test-threads num-cpus`.

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, HangCap, ProcessGuiCommandRunner,
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    ptr, thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{GetLastError, GlobalFree, HANDLE, HGLOBAL},
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, OpenClipboard,
            SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
    },
};

const CF_TEXT: u32 = 1;
const CF_UNICODETEXT: u32 = 13;

struct OpenClipboardGuard;

impl OpenClipboardGuard {
    fn open() -> Self {
        // Another owner may hold the clipboard. The old 20×10 ms retry is
        // under `MIN_HANG_CAP`, so the cap is that floor. The loop returns
        // as soon as `OpenClipboard` succeeds.
        let cap = HangCap::from_secs(5);
        loop {
            if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                return Self;
            }
            if cap.is_expired() {
                panic!(
                    "OpenClipboard failed before the hang cap (Win32 error {})",
                    unsafe { GetLastError() }
                );
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

/// One clipboard format from the host snapshot.
///
/// `Global` is an `HGLOBAL` memory object (`CF_TEXT`, `CF_DIB`, registered
/// formats, and the rest). `Skipped` is a GDI handle. `GlobalSize` /
/// `GlobalLock` on those handles is undefined and would garble a bitmap or
/// metafile the developer had on the clipboard. Restore writes back only
/// `Global`.
enum SavedClipboardFormat {
    Global { format: u32, bytes: Vec<u8> },
    Skipped(u32),
}

/// `WinUser.h` formats whose clipboard handle is a GDI object, not an
/// `HGLOBAL`. `CF_GDIOBJFIRST..=CF_GDIOBJLAST` is the private GDI range.
fn clipboard_format_is_gdi_handle(format: u32) -> bool {
    const CF_BITMAP: u32 = 2;
    const CF_METAFILEPICT: u32 = 3;
    const CF_PALETTE: u32 = 9;
    const CF_ENHMETAFILE: u32 = 14;
    const CF_DSPBITMAP: u32 = 0x0082;
    const CF_DSPMETAFILEPICT: u32 = 0x0083;
    const CF_DSPENHMETAFILE: u32 = 0x008E;
    const CF_GDIOBJFIRST: u32 = 0x0300;
    const CF_GDIOBJLAST: u32 = 0x03FF;
    matches!(
        format,
        CF_BITMAP
            | CF_METAFILEPICT
            | CF_PALETTE
            | CF_ENHMETAFILE
            | CF_DSPBITMAP
            | CF_DSPMETAFILEPICT
            | CF_DSPENHMETAFILE
    ) || (CF_GDIOBJFIRST..=CF_GDIOBJLAST).contains(&format)
}

/// Put the desktop clipboard back when this live test finishes, including
/// on panic. Other Windows tests stay on the in-memory backend; this file
/// is the one that opts into the real clipboard.
struct HostClipboardRestore {
    formats: Vec<SavedClipboardFormat>,
}

impl HostClipboardRestore {
    fn capture() -> Self {
        let _guard = OpenClipboardGuard::open();
        let mut formats = Vec::new();
        let mut skipped = Vec::new();
        let mut format = 0u32;
        loop {
            format = unsafe { EnumClipboardFormats(format) };
            if format == 0 {
                break;
            }
            if clipboard_format_is_gdi_handle(format) {
                skipped.push(format);
                formats.push(SavedClipboardFormat::Skipped(format));
                continue;
            }
            let Some(bytes) = copy_open_clipboard_format(format) else {
                continue;
            };
            formats.push(SavedClipboardFormat::Global { format, bytes });
        }
        if !skipped.is_empty() {
            println!(
                "HostClipboardRestore skipped GDI clipboard formats: {}",
                skipped
                    .iter()
                    .map(|format| format!("0x{format:04X}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
        Self { formats }
    }
}

fn copy_open_clipboard_format(format: u32) -> Option<Vec<u8>> {
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        return None;
    }
    let hglobal = handle as HGLOBAL;
    let size = unsafe { GlobalSize(hglobal) };
    if size == 0 {
        return None;
    }
    let locked = unsafe { GlobalLock(hglobal) };
    if locked.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(locked as *const u8, size) }.to_vec();
    unsafe {
        GlobalUnlock(hglobal);
    }
    Some(bytes)
}

impl Drop for HostClipboardRestore {
    fn drop(&mut self) {
        let _guard = OpenClipboardGuard::open();
        unsafe {
            EmptyClipboard();
        }
        for saved in &self.formats {
            let SavedClipboardFormat::Global { format, bytes } = saved else {
                continue;
            };
            let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
            if hmem.is_null() {
                continue;
            }
            let locked = unsafe { GlobalLock(hmem) };
            if locked.is_null() {
                unsafe {
                    GlobalFree(hmem);
                }
                continue;
            }
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), locked as *mut u8, bytes.len());
                GlobalUnlock(hmem);
                let placed = SetClipboardData(*format, hmem as HANDLE);
                if placed.is_null() {
                    GlobalFree(hmem);
                }
            }
        }
    }
}

fn set_win32_clipboard_bytes(format: u32, bytes: &[u8]) {
    let _guard = OpenClipboardGuard::open();
    assert_ne!(
        unsafe { EmptyClipboard() },
        0,
        "EmptyClipboard failed (Win32 error {})",
        unsafe { GetLastError() }
    );
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
    assert!(!hmem.is_null(), "GlobalAlloc failed");
    let locked = unsafe { GlobalLock(hmem) };
    assert!(!locked.is_null(), "GlobalLock failed");
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), locked as *mut u8, bytes.len());
        GlobalUnlock(hmem);
    }
    let placed = unsafe { SetClipboardData(format, hmem as HANDLE) };
    if placed.is_null() {
        let err = unsafe { GetLastError() };
        unsafe {
            GlobalFree(hmem);
        }
        panic!("SetClipboardData({format}) failed (Win32 error {err})");
    }
}

fn set_win32_unicodetext(text: &str) {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    let mut bytes = Vec::with_capacity(units.len() * 2);
    for unit in units {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    set_win32_clipboard_bytes(CF_UNICODETEXT, &bytes);
}

fn set_win32_cf_text(ascii: &[u8]) {
    let mut bytes = ascii.to_vec();
    bytes.push(0);
    set_win32_clipboard_bytes(CF_TEXT, &bytes);
}

fn read_win32_unicodetext() -> String {
    let _guard = OpenClipboardGuard::open();
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    assert!(!handle.is_null(), "CF_UNICODETEXT not present on clipboard");
    let hglobal = handle as HGLOBAL;
    let size = unsafe { GlobalSize(hglobal) };
    let locked = unsafe { GlobalLock(hglobal) };
    assert!(!locked.is_null(), "GlobalLock failed");
    let raw = unsafe { std::slice::from_raw_parts(locked as *const u8, size) };
    let mut units = Vec::new();
    for pair in raw.chunks_exact(2) {
        let unit = u16::from_le_bytes([pair[0], pair[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    unsafe {
        GlobalUnlock(hglobal);
    }
    String::from_utf16(&units).expect("valid UTF-16LE clipboard text")
}

fn wait_for_json(path: &Path, timeout: Duration) -> Value {
    let cap = HangCap::new(timeout);
    loop {
        if let Ok(bytes) = fs::read(path)
            && let Ok(val) = serde_json::from_slice(&bytes)
        {
            return val;
        }
        cap.assert_not_expired(path.display());
        thread::sleep(Duration::from_millis(20));
    }
}

fn eval_step(artifacts: &Path, label: &str, elisp: &str) -> Result<Value, String> {
    let result_path = artifacts.join("result.json");
    let _ = fs::remove_file(&result_path);
    let staging_path = artifacts.join("step.el.staging");
    let step_path = artifacts.join("step.el");
    fs::write(&staging_path, elisp).map_err(|err| format!("write {label}: {err}"))?;
    fs::rename(&staging_path, &step_path).map_err(|err| format!("publish {label}: {err}"))?;
    let result = wait_for_json(&result_path, Duration::from_secs(15));
    let _ = fs::remove_file(&result_path);
    if result["ok"] != true {
        return Err(format!("{label} failed: {result}"));
    }
    Ok(result["value"].clone())
}

fn exercise_windows_clipboard(artifacts: &Path) -> Result<(), String> {
    let ready = wait_for_json(&artifacts.join("ready.txt"), Duration::from_secs(30));
    if ready["window-system"] != "neo"
        || ready["system-type"] != "windows-nt"
        || ready["selection-coding-system"] != "utf-16le-dos"
    {
        return Err(format!("unexpected startup state: {ready}"));
    }

    // 1. Foreign CF_UNICODETEXT with CRLF + Unicode.
    set_win32_unicodetext("line1\r\nline2\r\ncaf\u{e9}\r\n\u{4e16}\u{754c}");
    let step1 = eval_step(
        artifacts,
        "cf-unicodetext-crlf",
        r#"(let* ((s (gui-get-selection 'CLIPBOARD 'STRING))
                  (cs (format "%s" last-coding-system-used))
                  (u (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
             `((str . ,s) (cs . ,cs) (utf8 . ,u)))"#,
    )?;
    assert_eq!(step1["str"], "line1\nline2\ncaf\u{e9}\n\u{4e16}\u{754c}");
    assert_eq!(step1["cs"], "utf-16le-dos");
    assert_eq!(step1["utf8"], "line1\nline2\ncaf\u{e9}\n\u{4e16}\u{754c}");

    // 2. Foreign CF_UNICODETEXT with lone CR and mixed CR/CRLF.
    set_win32_unicodetext("lone\rcr");
    let step2 = eval_step(
        artifacts,
        "cf-unicodetext-lone-cr",
        r#"(gui-get-selection 'CLIPBOARD 'STRING)"#,
    )?;
    assert_eq!(step2, "lone\rcr");

    set_win32_unicodetext("a\r\nb\rc\nd");
    let step3 = eval_step(
        artifacts,
        "cf-unicodetext-mixed",
        r#"(gui-get-selection 'CLIPBOARD 'STRING)"#,
    )?;
    assert_eq!(step3, "a\nb\rc\nd");

    // 3. Foreign CF_TEXT only (pure ASCII CRLF + lone CR):
    //    - Under default `utf-16le-dos', Windows synthesizes CF_UNICODETEXT,
    //      so GNU decodes with `utf-16le-dos'.
    //    - Under a non-UTF-16 coding system (`iso-latin-1-dos'), GNU selects
    //      CF_TEXT and takes the pure-ASCII `no_decode' fast path, setting
    //      `last-coding-system-used' to `raw-text'.
    set_win32_cf_text(b"ascii\r\nline2\rlone\r\n");
    let step4 = eval_step(
        artifacts,
        "cf-text-only",
        r#"(let* ((s-def (gui-get-selection 'CLIPBOARD 'STRING))
                  (cs-def (format "%s" last-coding-system-used))
                  (s-raw (let ((selection-coding-system 'iso-latin-1-dos))
                           (gui-get-selection 'CLIPBOARD 'STRING)))
                  (cs-raw (format "%s" last-coding-system-used)))
             `((str-def . ,s-def)
               (cs-def . ,cs-def)
               (str-raw . ,s-raw)
               (cs-raw . ,cs-raw)))"#,
    )?;
    assert_eq!(step4["str-def"], "ascii\nline2\rlone\n");
    assert_eq!(step4["cs-def"], "utf-16le-dos");
    assert_eq!(step4["str-raw"], "ascii\nline2\rlone\n");
    assert_eq!(step4["cs-raw"], "raw-text");

    // 4. next-selection-coding-system / selection-coding-system overrides,
    //    inhibit-eol-conversion, and GNU invalid-coding error contract:
    //    - `gui-get-selection' wraps `w32-get-clipboard-data' in
    //      `with-demoted-errors' (`lisp/term/w32-win.el:420') and returns nil.
    //    - Direct `w32-get-clipboard-data' and `gui-set-selection' signal
    //      `(error "Coding system is invalid or doesn't have an eol variant for dos line ends" no-conversion)'.
    set_win32_unicodetext("x\r\ny\rz\n");
    let step5 = eval_step(
        artifacts,
        "coding-overrides",
        r#"(let* ((next-res (progn
                              (setq next-selection-coding-system 'utf-16le-unix)
                              (list (gui-get-selection 'CLIPBOARD 'STRING)
                                    (null next-selection-coding-system)
                                    (format "%s" last-coding-system-used))))
                  (u8-res (let ((selection-coding-system 'utf-8-unix))
                            (list (gui-get-selection 'CLIPBOARD 'STRING)
                                  (format "%s" last-coding-system-used))))
                  (inh-res (let ((inhibit-eol-conversion t))
                             (gui-get-selection 'CLIPBOARD 'STRING)))
                  (demoted-res (let ((next-selection-coding-system 'no-conversion))
                                 (gui-get-selection 'CLIPBOARD 'STRING)))
                  (direct-err (condition-case err
                                  (let ((next-selection-coding-system 'no-conversion))
                                    (w32-get-clipboard-data)
                                    "no-error")
                                (error (format "%S" err))))
                  (write-err (condition-case err
                                 (let ((next-selection-coding-system 'no-conversion))
                                   (gui-set-selection 'CLIPBOARD "x")
                                   "no-error")
                               (error (format "%S" err)))))
             `((next-str . ,(nth 0 next-res))
               (next-cleared . ,(if (nth 1 next-res) t :json-false))
               (next-cs . ,(nth 2 next-res))
               (u8-str . ,(nth 0 u8-res))
               (u8-cs . ,(nth 1 u8-res))
               (inhibited . ,inh-res)
               (demoted-nil . ,(if (null demoted-res) t :json-false))
               (direct-err . ,direct-err)
               (write-err . ,write-err)))"#,
    )?;
    assert_eq!(step5["next-str"], "x\ny\rz\n");
    assert_eq!(step5["next-cleared"], true);
    assert_eq!(step5["next-cs"], "utf-16le-dos");
    assert_eq!(step5["u8-str"], "x\ny\rz\n");
    assert_eq!(step5["u8-cs"], "raw-text");
    assert_eq!(step5["inhibited"], "x\r\ny\rz\n");
    assert_eq!(step5["demoted-nil"], true);
    assert_eq!(
        step5["direct-err"],
        "(error \"Coding system is invalid or doesn't have an eol variant for dos line ends\" no-conversion)"
    );
    assert_eq!(
        step5["write-err"],
        "(error \"Coding system is invalid or doesn't have an eol variant for dos line ends\" no-conversion)"
    );

    // 5. Encode side (LF -> CRLF on Win32 clipboard) + GNU self-owned read
    //    contract (`src/w32select.c:979-982`: reading our own clipboard returns
    //    nil so `gui--selection-value-internal' does not duplicate kill-ring).
    let step6 = eval_step(
        artifacts,
        "encode-and-self-read",
        r#"(progn
             (gui-set-selection 'CLIPBOARD "from\nneomacs\rlone")
             (if (null (gui-get-selection 'CLIPBOARD 'STRING))
                 t
               :json-false))"#,
    )?;
    assert_eq!(step6, true);
    assert_eq!(read_win32_unicodetext(), "from\r\nneomacs\rlone");
    Ok(())
}

#[test]
fn native_windows_clipboard_normalizes_crlf_and_preserves_lone_cr() {
    let _host_clipboard = HostClipboardRestore::capture();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-clipboard-windows")
        .expect("create owned GUI scratch");
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs.exe"));

    // Batch mode (`window-system' nil) shares the real `w32select' subrs via
    // unmodified `lisp/term/w32-nt.el`: it initializes `selection-coding-system'
    // to `utf-16le-dos', reads/normalizes foreign Win32 clipboard CRLF, and
    // lets `kill-region'/`yank' write CRLF back to the OS clipboard without any
    // `void-function' errors.
    set_win32_unicodetext("batch\r\nline2\rlone");
    let batch = std::process::Command::new(&binary)
        .args([
            "-Q",
            "--batch",
            "--eval",
            r#"(let* ((cs selection-coding-system)
                      (got (gui-get-selection 'CLIPBOARD 'STRING))
                      (yanked (with-temp-buffer
                                (insert "abc\ndef")
                                (kill-region (point-min) (point-max))
                                (yank)
                                (buffer-string))))
                 (princ (prin1-to-string (list cs got yanked))))"#,
        ])
        .env("NEOMACS_W32_ISOLATED_CLIPBOARD", "0")
        .output()
        .expect("run neomacs --batch w32select check");
    assert!(
        batch.status.success(),
        "batch w32select check failed: status={:?} stdout={:?} stderr={:?}",
        batch.status,
        String::from_utf8_lossy(&batch.stdout),
        String::from_utf8_lossy(&batch.stderr),
    );
    assert_eq!(
        String::from_utf8_lossy(&batch.stdout).trim(),
        "(utf-16le-dos \"batch\nline2\rlone\" \"abc\ndef\")"
    );
    let batch_stderr = String::from_utf8_lossy(&batch.stderr);
    assert!(
        !batch_stderr.contains("w32-get-clipboard-data") && !batch_stderr.contains("void-function"),
        "batch w32select emitted unexpected stderr: {batch_stderr:?}"
    );
    assert_eq!(read_win32_unicodetext(), "abc\r\ndef");

    let plan = GuiTestPlan::new(
        GuiBackend::Windows,
        &root,
        &artifacts,
        GuiScenario::new(
            "native-display-windows-clipboard",
            root.join("crates/neomacs-gui-tests/fixtures/native-windows-clipboard.el"),
        ),
    )
    .with_program(binary)
    .with_env(
        "NEOMACS_WINDOWS_CLIPBOARD_CONTROL",
        artifacts.to_string_lossy(),
    )
    .with_env("NEOMACS_W32_ISOLATED_CLIPBOARD", "0");

    let (run, observation) = thread::scope(|scope| {
        let run = scope.spawn(|| {
            plan.run_with(
                &mut ProcessGuiCommandRunner,
                GuiRunOptions::with_timeout(Duration::from_secs(60)),
            )
        });
        let observation = exercise_windows_clipboard(&artifacts);
        let _ = fs::write(artifacts.join("done.txt"), "done");
        (run.join().expect("runner thread"), observation)
    });

    assert!(observation.is_ok(), "{observation:?}");
    let result = run.expect("run windows clipboard contract");
    assert_eq!(result.exit_code, Some(0), "{result:#?}");
    assert!(!result.timed_out, "{result:#?}");
}

/// Classifier only. It does not open the desktop clipboard, so it does not
/// race the live row above.
#[test]
fn host_clipboard_restore_skips_gdi_handles_and_keeps_hglobal_formats() {
    const CF_DIB: u32 = 8;
    const CF_DIBV5: u32 = 17;
    const CF_HDROP: u32 = 15;
    const CF_GDIOBJFIRST: u32 = 0x0300;
    const CF_GDIOBJLAST: u32 = 0x03FF;
    for format in [
        2u32,   // CF_BITMAP
        3,      // CF_METAFILEPICT
        9,      // CF_PALETTE
        14,     // CF_ENHMETAFILE
        0x0082, // CF_DSPBITMAP
        0x0083, // CF_DSPMETAFILEPICT
        0x008E, // CF_DSPENHMETAFILE
        CF_GDIOBJFIRST,
        CF_GDIOBJFIRST + 1,
        CF_GDIOBJLAST,
    ] {
        assert!(
            clipboard_format_is_gdi_handle(format),
            "format {format:#06x} must be skipped"
        );
    }
    for format in [
        CF_TEXT,
        CF_UNICODETEXT,
        7, // CF_OEMTEXT
        CF_DIB,
        CF_DIBV5,
        CF_HDROP,
        CF_GDIOBJFIRST - 1,
        CF_GDIOBJLAST + 1,
        0xC000, // registered formats are HGLOBAL
    ] {
        assert!(
            !clipboard_format_is_gdi_handle(format),
            "format {format:#06x} must be snapshotted as HGLOBAL"
        );
    }
}
