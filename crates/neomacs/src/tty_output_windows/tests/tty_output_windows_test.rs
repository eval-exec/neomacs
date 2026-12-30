use super::*;
use neomacs_display_protocol::TerminalColor;
use neomacs_display_protocol::menu::{
    TerminalMenuCell, TerminalMenuGlyph, TerminalMenuPicture, TerminalMenuRow,
};

/// Owns a process-private Windows console allocated specifically for one test.
///
/// Detaching any inherited console (`FreeConsole`) and allocating a fresh one
/// (`AllocConsole`) isolates `CONOUT$`, console modes, cursor state, and
/// alternate screen buffers across parallel `nextest` test processes while
/// preserving the test runner's redirected `STD_INPUT_HANDLE` /
/// `STD_OUTPUT_HANDLE` / `STD_ERROR_HANDLE` pipes. Fails loudly if console
/// allocation or handle verification fails (never silently skips).
struct OwnedPrivateConsole {
    saved_stdin: windows_sys::Win32::Foundation::HANDLE,
    saved_stdout: windows_sys::Win32::Foundation::HANDLE,
    saved_stderr: windows_sys::Win32::Foundation::HANDLE,
}

impl OwnedPrivateConsole {
    fn restore_std_handles(
        stdin: windows_sys::Win32::Foundation::HANDLE,
        stdout: windows_sys::Win32::Foundation::HANDLE,
        stderr: windows_sys::Win32::Foundation::HANDLE,
    ) {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{
            STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
        };
        for (which, handle) in [
            (STD_INPUT_HANDLE, stdin),
            (STD_OUTPUT_HANDLE, stdout),
            (STD_ERROR_HANDLE, stderr),
        ] {
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                // SAFETY: `handle` was retrieved from `GetStdHandle` before
                // `AllocConsole` overwrote the PEB standard-handle slots.
                unsafe {
                    SetStdHandle(which, handle);
                }
            }
        }
    }

    fn acquire() -> Self {
        use windows_sys::Win32::System::Console::{
            AllocConsole, FreeConsole, GetConsoleWindow, GetStdHandle, STD_ERROR_HANDLE,
            STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        assert_eq!(
            std::env::var("NEXTEST_EXECUTION_MODE").as_deref(),
            Ok("process-per-test"),
            "OwnedPrivateConsole mutates process-global Win32 console attachment (FreeConsole/AllocConsole) and requires `cargo nextest run` process-per-test isolation"
        );
        // SAFETY: `GetStdHandle` queries the current process PEB standard
        // handle slots without taking ownership.
        let saved_stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let saved_stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        let saved_stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };

        // SAFETY: Detach any inherited shared console before allocating a
        // process-private console. Failing when no console is attached is
        // expected and ignored.
        let _ = unsafe { FreeConsole() };

        // SAFETY: Allocates a fresh console for this test process.
        if unsafe { AllocConsole() } == 0 {
            let err = io::Error::last_os_error();
            Self::restore_std_handles(saved_stdin, saved_stdout, saved_stderr);
            panic!("AllocConsole failed while acquiring a private Windows test console: {err}");
        }

        // Restore redirected test-runner pipes so libtest/nextest capture
        // stdout/stderr while `CONOUT$` and `GetConsoleWindow()` target our
        // private console.
        Self::restore_std_handles(saved_stdin, saved_stdout, saved_stderr);

        let guard = Self {
            saved_stdin,
            saved_stdout,
            saved_stderr,
        };

        // SAFETY: `GetConsoleWindow` takes no arguments and returns NULL only
        // when the process has no attached console.
        assert!(
            !unsafe { GetConsoleWindow() }.is_null(),
            "private Windows test console missing after AllocConsole (GetConsoleWindow returned NULL)"
        );
        guard
    }
}

impl Drop for OwnedPrivateConsole {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Console::FreeConsole;
        // SAFETY: Detaches and tears down this test process's private console
        // after `Session` handles have dropped, then keeps runner pipes bound.
        let _ = unsafe { FreeConsole() };
        Self::restore_std_handles(self.saved_stdin, self.saved_stdout, self.saved_stderr);
    }
}

#[test]
fn legacy_palette_preserves_defaults_and_realized_inverse_colors() {
    let mut attrs = CellAttrs::default();
    assert_eq!(legacy_attributes(&attrs, 0x17), 0x17);
    attrs.inverse = true;
    assert_eq!(legacy_attributes(&attrs, 0x17), 0x71);
    // With `lisp/term/w32console.el`, legacy non-VTP indices are already VGA
    // BGR (red=4, blue=1), matching GNU `w32_face_attributes` (w32console.c:854-858).
    attrs.fg = Some(TerminalColor::Indexed(4)); // VGA red -> 0x04
    attrs.bg = Some(TerminalColor::Indexed(1)); // VGA blue -> 0x10
    assert_eq!(legacy_attributes(&attrs, 0x17), 0x14);
    attrs.fg = Some(TerminalColor::Indexed(256));
    assert_eq!(legacy_attributes(&attrs, 0x17), 0x11);
}

#[test]
fn native_vt_console_negotiates_renders_and_restores_output_mode() {
    let _console = OwnedPrivateConsole::acquire();
    let original = ScreenBuffer::current().unwrap();
    let original_mode = ConsoleMode::from(original.handle().clone()).mode().unwrap();
    let mut session = Session::new().unwrap();
    assert!(session.vt, "modern Windows CI must support the VT path");
    assert_eq!(
        ConsoleMode::from(original.handle().clone()).mode().unwrap(),
        original_mode
    );
    session.enter(&[]).unwrap();
    let mode = ConsoleMode::from(original.handle().clone()).mode().unwrap();
    assert_ne!(mode & VIRTUAL_TERMINAL_PROCESSING, 0);
    session
        .console()
        .write_char_buffer(b"\x1b[2;3H\x1b[38;2;1;2;3mA\x1b[0m")
        .unwrap();
    let active = ScreenBuffer::current().unwrap();
    let info = active.info().unwrap();
    assert_eq!(info.cursor_pos().x, info.terminal_window().left + 3);
    assert_eq!(info.cursor_pos().y, info.terminal_window().top + 1);
    session.leave(&[]).unwrap();
    assert_eq!(
        ConsoleMode::from(original.handle().clone()).mode().unwrap(),
        original_mode
    );
}

#[test]
fn native_legacy_console_restores_the_original_screen_and_mode() {
    let _console = OwnedPrivateConsole::acquire();
    let mut session = Session::new().unwrap();
    let original = session.original.info().unwrap();
    let original_cursor = cursor_info::get(&session.original).unwrap();
    session.vt = false; // Exercise the fallback even on modern Windows.
    ConsoleMode::from(session.original.handle().clone())
        .set_mode(session.original_mode)
        .unwrap();
    session.enter(&[]).unwrap();
    assert!(session.alternate.is_some());
    let mut painter = LegacyPainter { session: &session };
    painter.begin(80, 24).unwrap();
    assert!(!cursor_info::get(session.screen()).unwrap().1);
    painter
        .row(
            0,
            &[{
                let mut cell = TtyCell::default();
                cell.set_ch('A');
                cell
            }],
        )
        .unwrap();
    painter
        .finish(TerminalCursorState::Visible {
            row: 0,
            col: 1,
            shape: TerminalCursorShape::Block,
        })
        .unwrap();
    for (shape, expected) in [
        (TerminalCursorShape::Block, 99),
        (TerminalCursorShape::Underline, 25),
        (TerminalCursorShape::Bar, 99),
    ] {
        painter
            .finish(TerminalCursorState::Visible {
                row: 0,
                col: 1,
                shape,
            })
            .unwrap();
        assert_eq!(
            cursor_info::get(session.screen()).unwrap(),
            (expected, true)
        );
    }
    painter.begin(80, 24).unwrap();
    painter.finish(TerminalCursorState::Hidden).unwrap();
    assert!(!cursor_info::get(session.screen()).unwrap().1);
    let window = session
        .alternate
        .as_ref()
        .unwrap()
        .info()
        .unwrap()
        .terminal_window();
    let position = session
        .alternate
        .as_ref()
        .unwrap()
        .info()
        .unwrap()
        .cursor_pos();
    assert_eq!(position.x, window.left + 1);
    assert_eq!(position.y, window.top);
    session.leave(&[]).unwrap();
    let restored = ScreenBuffer::current().unwrap();
    assert_eq!(cursor_info::get(&restored).unwrap(), original_cursor);
    assert_eq!(restored.info().unwrap().cursor_pos(), original.cursor_pos());
    assert_eq!(restored.info().unwrap().attributes(), original.attributes());
    assert_eq!(
        ConsoleMode::from(restored.handle().clone()).mode().unwrap(),
        session.original_mode
    );
}

/// Issue #935: on a real per-test Windows console (`AllocConsole`),
/// `console_window_size_cells`, `initial_tty_winsize_cells`, and
/// `initial_tty_startup_cells` read the visible `srWindow` viewport (never the
/// scrollback buffer height `dwSize`), work with `TERM` unset, and match GNU's
/// `CONOUT$` / `19200` baud defaults (`src/sysdep.c:1424-1434`, `src/term.c:4741`).
#[test]
fn native_console_window_size_reads_srwindow_not_scrollback_buffer() {
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo,
    };

    let _console = OwnedPrivateConsole::acquire();
    let screen = ScreenBuffer::current().unwrap();
    // SAFETY: `CONSOLE_SCREEN_BUFFER_INFO` is a plain Win32 C struct and
    // `screen` owns a live console handle for the duration of this call.
    let mut raw_info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    assert_ne!(
        unsafe { GetConsoleScreenBufferInfo((*screen.handle()).cast(), &mut raw_info) },
        0,
        "GetConsoleScreenBufferInfo must succeed on attached console"
    );
    let expected_cols =
        u32::try_from(i32::from(raw_info.srWindow.Right) - i32::from(raw_info.srWindow.Left) + 1)
            .expect("positive srWindow width");
    let expected_rows =
        u32::try_from(i32::from(raw_info.srWindow.Bottom) - i32::from(raw_info.srWindow.Top) + 1)
            .expect("positive srWindow height");
    assert!(
        expected_cols >= 3 && expected_rows >= 3,
        "attached console viewport must be at least 3x3, got {expected_cols}x{expected_rows}"
    );
    assert_eq!(
        console_window_size_cells().unwrap(),
        (expected_cols, expected_rows)
    );
    assert_eq!(
        tty_init::initial_tty_winsize_cells(),
        (expected_cols, expected_rows)
    );
    assert_eq!(tty_init::initial_tty_open_failure(), None);
    assert_eq!(
        tty_init::initial_tty_startup_cells(),
        Ok((expected_cols, expected_rows))
    );
    assert_eq!(tty_init::default_controlling_tty_name(), "CONOUT$");
    assert_eq!(tty_init::detect_baud_rate(), 19200);
    // When the attached console has a taller scrollback buffer (the cmd.exe /
    // conhost default), verify we returned the viewport height, not dwSize.Y.
    let buffer_rows = u32::try_from(raw_info.dwSize.Y).unwrap_or(0);
    if buffer_rows > expected_rows {
        assert_ne!(
            tty_init::initial_tty_winsize_cells().1,
            buffer_rows,
            "initial_tty_winsize_cells must report srWindow height, not dwSize.Y scrollback"
        );
    }
}

#[test]
fn a_menu_has_its_colors_on_a_vt_console() {
    let attrs = CellAttrs {
        fg: Some(TerminalColor::Direct { r: 1, g: 2, b: 3 }),
        bold: true,
        ..CellAttrs::default()
    };
    let picture = TerminalMenuPicture {
        rows: vec![TerminalMenuRow {
            start: TerminalMenuCell { row: 4, column: 9 },
            glyphs: " One "
                .chars()
                .map(|base| TerminalMenuGlyph {
                    base,
                    marks: String::new(),
                    columns: 1,
                })
                .collect(),
            attrs,
        }],
        cursor: TerminalMenuCell { row: 4, column: 9 },
    };
    let mut rif = TtyRif::new(80, 24);
    rif.diff_and_render();
    let _ = rif.take_output();
    rif.set_menu_overlay(&picture);
    rif.diff_and_render();
    let text = String::from_utf8(rif.take_output()).unwrap();
    assert!(text.contains("\x1b[?25l"), "{text:?}");
    assert!(text.contains("38;2;1;2;3"), "{text:?}");
    assert!(text.contains(" One "), "{text:?}");
    assert!(text.contains("\x1b[5;10H"), "{text:?}");
    assert!(!text.contains("\x1b[?25h"), "{text:?}");
}
