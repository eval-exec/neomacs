use super::*;
use neomacs_display_protocol::TerminalColor;

/// These cases drive the real Windows console.  CI runs this family in an
/// owned console (`native-contract.yml`, CREATE_NEW_CONSOLE); a console-less
/// runner reports the skip instead of panicking in `ScreenBuffer::current`.
fn require_attached_console() -> bool {
    use windows_sys::Win32::System::Console::GetConsoleWindow;
    // SAFETY: GetConsoleWindow takes no arguments and returns a borrowed handle
    // (NULL when the process has no console).
    if unsafe { GetConsoleWindow() }.is_null() {
        eprintln!(
            "skipping: no attached Windows console; run this family in an owned console (CI uses CREATE_NEW_CONSOLE)"
        );
        return false;
    }
    true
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
    if !require_attached_console() {
        return;
    }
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
    if !require_attached_console() {
        return;
    }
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
        .finish(Some((0, 1, TerminalCursorShape::Block)))
        .unwrap();
    for (shape, expected) in [
        (TerminalCursorShape::Block, 99),
        (TerminalCursorShape::Underline, 25),
        (TerminalCursorShape::Bar, 99),
    ] {
        painter.finish(Some((0, 1, shape))).unwrap();
        assert_eq!(
            cursor_info::get(session.screen()).unwrap(),
            (expected, true)
        );
    }
    painter.begin(80, 24).unwrap();
    painter.finish(None).unwrap();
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

/// Issue #935: on a real attached Windows console (`CREATE_NEW_CONSOLE` in CI),
/// `console_window_size_cells`, `initial_tty_winsize_cells`, and
/// `initial_tty_startup_cells` read the visible `srWindow` viewport (never the
/// scrollback buffer height `dwSize`), work with `TERM` unset, and match GNU's
/// `CONOUT$` / `19200` baud defaults (`src/sysdep.c:1424-1434`, `src/term.c:4741`).
#[test]
fn native_console_window_size_reads_srwindow_not_scrollback_buffer() {
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo,
    };

    if !require_attached_console() {
        return;
    }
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
