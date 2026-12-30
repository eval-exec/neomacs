//! Windows output mode and screen-buffer ownership.
//! Crossterm owns handles; the cursor adapter uses Microsoft windows-sys bindings.
use super::super::tty_init;
use super::{MenuCursor, MenuRow};
use crossterm::Command;
use crossterm_winapi::{Console, ConsoleMode, ScreenBuffer};
use neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities;
use neomacs_display_runtime::backend::tty::rif::painter::{
    CellOutput, TtyPainter, encode_cells_with,
};
use neomacs_display_runtime::backend::tty::rif::{CellAttrs, TerminalCursorShape, TtyCell, TtyRif};
use neovm_core::emacs_core::terminal::w32bell::{MessageBeep, message_beep};
use neovm_core::emacs_core::terminal::w32console::{
    W32VirtualTerminalMode, w32_console_legacy_char_attr,
};
use std::cell::RefCell;
use std::io;

const PROCESSED_OUTPUT: u32 = 1;
const VIRTUAL_TERMINAL_PROCESSING: u32 = 4;
const DISABLE_NEWLINE_AUTO_RETURN: u32 = 8;

thread_local! { static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) }; }

fn with_session<T>(operation: impl FnOnce(&mut Session) -> io::Result<T>) -> io::Result<T> {
    SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(Session::new()?);
        }
        operation(slot.as_mut().expect("initialized console session"))
    })
}

struct Session {
    original: ScreenBuffer,
    original_mode: u32,
    original_attributes: u16,
    alternate: Option<ScreenBuffer>,
    vt: bool,
    active: bool,
}

impl Session {
    fn new() -> io::Result<Self> {
        let original = ScreenBuffer::current()?;
        let mode = ConsoleMode::from(original.handle().clone());
        let original_mode = mode.mode()?;
        let original_attributes = original.info()?.attributes();
        // Probe the actual handle. TERM and crossterm's ANSI heuristic cannot
        // establish whether this console accepts virtual-terminal processing.
        let vt = windows_version::OsVersion::current()
            >= windows_version::OsVersion::new(10, 0, 0, 15064)
            && mode
                .set_mode(
                    original_mode
                        | PROCESSED_OUTPUT
                        | VIRTUAL_TERMINAL_PROCESSING
                        | DISABLE_NEWLINE_AUTO_RETURN,
                )
                .is_ok();
        // Capability discovery must not leave the shell's output mode changed,
        // including when startup exits before raw mode is entered.
        mode.set_mode(original_mode)?;
        Ok(Self {
            original,
            original_mode,
            original_attributes,
            alternate: None,
            vt,
            active: false,
        })
    }

    fn screen(&self) -> &ScreenBuffer {
        self.alternate.as_ref().unwrap_or(&self.original)
    }

    fn console(&self) -> Console {
        Console::from(
            self.alternate
                .as_ref()
                .unwrap_or(&self.original)
                .handle()
                .clone(),
        )
    }

    fn enter(&mut self, set_strings: &[u8]) -> io::Result<()> {
        if self.active {
            return Ok(());
        }
        if self.vt {
            ConsoleMode::from(self.original.handle().clone()).set_mode(
                self.original_mode
                    | PROCESSED_OUTPUT
                    | VIRTUAL_TERMINAL_PROCESSING
                    | DISABLE_NEWLINE_AUTO_RETURN,
            )?;
            self.active = true;
            for chunk in super::super::tty_init::tty_vt_enter_chunks(set_strings) {
                if !chunk.is_empty() {
                    self.console().write_char_buffer(chunk)?;
                }
            }
        } else {
            let alternate = ScreenBuffer::create()?;
            // Disable automatic wrapping: writing the bottom-right cell must
            // not scroll the screen behind the renderer's model.
            ConsoleMode::from(alternate.handle().clone()).set_mode(PROCESSED_OUTPUT)?;
            alternate.show()?;
            self.alternate = Some(alternate);
            self.active = true;
        }
        Ok(())
    }

    fn leave(&mut self, reset_strings: &[u8]) -> io::Result<()> {
        let output = (|| {
            if self.active {
                if self.vt {
                    for chunk in super::super::tty_init::tty_vt_leave_chunks(reset_strings) {
                        if !chunk.is_empty() {
                            self.console().write_char_buffer(chunk)?;
                        }
                    }
                } else {
                    self.original.show()?;
                    self.alternate = None;
                }
                self.active = false;
            }
            Ok(())
        })();
        // Restore the mode even if writing the exit sequence fails.
        let restored =
            ConsoleMode::from(self.original.handle().clone()).set_mode(self.original_mode);
        output.and(restored)
    }

    fn move_to(&self, row: usize, col: usize) -> io::Result<()> {
        let window = self
            .alternate
            .as_ref()
            .unwrap_or(&self.original)
            .info()?
            .terminal_window();
        let x = i16::try_from(col)
            .ok()
            .and_then(|col| col.checked_add(window.left));
        let y = i16::try_from(row)
            .ok()
            .and_then(|row| row.checked_add(window.top));
        let (Some(x), Some(y)) = (x, y) else {
            return Err(io::Error::other("console coordinate out of range"));
        };
        crossterm::cursor::MoveTo(
            u16::try_from(x).map_err(io::Error::other)?,
            u16::try_from(y).map_err(io::Error::other)?,
        )
        .execute_winapi()
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.leave(&[]);
    }
}

pub(crate) fn check() -> Result<(), String> {
    with_session(|_| Ok(())).map_err(|error| error.to_string())
}

/// Query the visible Windows console window dimensions in character cells
/// (`srWindow.Right - srWindow.Left + 1`, `srWindow.Bottom - srWindow.Top + 1`),
/// matching GNU `get_tty_size` (`src/sysdep.c:1424-1434`) and
/// `initialize_w32_display` (`src/w32console.c:1111-1114`).
///
/// Queries the active console screen buffer (`CONOUT$`) first so processes
/// attached to a console with redirected stdout still see their viewport, and
/// falls back to `GetStdHandle(STD_OUTPUT_HANDLE)` when `CONOUT$` is
/// unavailable (for example under an inherited ConPTY handle). Uses `srWindow`,
/// never the scrollback buffer size `dwSize`, and does not initialize the
/// thread-local output `Session`.
pub(crate) fn console_window_size_cells() -> io::Result<(u32, u32)> {
    match ScreenBuffer::current() {
        Ok(screen) => match console_info::window_size_cells((*screen.handle()).cast()) {
            Ok(size) => Ok(size),
            Err(_) => console_info::std_output_window_size_cells(),
        },
        Err(_) => console_info::std_output_window_size_cells(),
    }
}
/// Snapshot of the probed Windows console state for Lisp `w32console`
/// primitives and `w32--terminal-is-conhost` (`src/w32console.c:1034-1038`,
/// `:1082-1084`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct W32ConsoleInitSnapshot {
    pub(crate) vt_mode: W32VirtualTerminalMode,
    pub(crate) initial_attributes: u16,
    pub(crate) is_conhost: bool,
}

pub(crate) fn console_init_snapshot() -> Option<W32ConsoleInitSnapshot> {
    with_session(|session| {
        let virt_flags = PROCESSED_OUTPUT | VIRTUAL_TERMINAL_PROCESSING;
        Ok(W32ConsoleInitSnapshot {
            vt_mode: W32VirtualTerminalMode::from_enabled(session.vt),
            initial_attributes: session.original_attributes,
            is_conhost: (session.original_mode & virt_flags) != virt_flags,
        })
    })
    .ok()
}

pub(crate) fn attributes() -> TtyAttributeCapabilities {
    let vt = with_session(|session| Ok(session.vt)).unwrap_or(false);
    let mut caps =
        TtyAttributeCapabilities::full_with_color_cells(if vt { 16_777_216 } else { 16 });
    if !vt {
        caps.italic_sequence = None;
        caps.dim_sequence = None;
        caps.strike_through_sequence = None;
        caps.styled_underline = None;
    }
    caps
}
pub(crate) fn enter_with(set_strings: &[u8]) -> io::Result<()> {
    with_session(|session| {
        if let Err(error) = session.enter(set_strings) {
            let _ = session.leave(&[]);
            Err(error)
        } else {
            Ok(())
        }
    })
}
pub(crate) fn leave_with(reset_strings: &[u8]) -> io::Result<()> {
    with_session(|session| session.leave(reset_strings))
}

pub(crate) fn render(rif: &mut TtyRif) -> io::Result<()> {
    with_session(|session| {
        if session.vt {
            rif.diff_and_render();
            let body = rif.take_output();
            if body.is_empty() {
                // A silent frame (NEOMACS_TTY_SILENT): nothing changed.
                return Ok(());
            }
            let mut bytes = b"\x1b[4l\x1b[0m".to_vec();
            bytes.extend_from_slice(&body);
            if let Err(error) = session.console().write_char_buffer(&bytes) {
                rif.force_redraw();
                return Err(error);
            }
            Ok(())
        } else {
            rif.paint(&mut LegacyPainter { session })
        }
    })
}

struct LegacyPainter<'a> {
    session: &'a Session,
}
impl TtyPainter for LegacyPainter<'_> {
    fn begin(&mut self, _: usize, _: usize) -> io::Result<()> {
        cursor_info::set(self.session.screen(), 99, false)
    }
    fn row(&mut self, row: usize, cells: &[TtyCell]) -> io::Result<()> {
        self.session.move_to(row, 0)?;
        let console = self.session.console();
        let default_attributes =
            w32_console_legacy_char_attr().unwrap_or(self.session.original_attributes);
        let mut last = None;
        let mut text = String::new();
        for cell in cells.iter().filter(|cell| !cell.padding()) {
            let attributes = legacy_attributes(&cell.attrs(), default_attributes);
            if last != Some(attributes) {
                if !text.is_empty() {
                    console.write_char_buffer(text.as_bytes())?;
                    text.clear();
                }
                console.set_text_attribute(attributes)?;
                last = Some(attributes);
            }
            text.push(cell.ch());
            if let Some(extenders) = cell.extenders() {
                text.push_str(extenders);
            }
        }
        if !text.is_empty() {
            console.write_char_buffer(text.as_bytes())?;
        }
        Ok(())
    }
    fn finish(&mut self, cursor: Option<(u16, u16, TerminalCursorShape)>) -> io::Result<()> {
        let default_attributes =
            w32_console_legacy_char_attr().unwrap_or(self.session.original_attributes);
        self.session
            .console()
            .set_text_attribute(default_attributes)?;
        if let Some((row, col, shape)) = cursor {
            self.session.move_to(usize::from(row), usize::from(col))?;
            // Legacy consoles specify horizontal cursor height, not a vertical
            // bar. Use GNU's nearly full-cell block for that fallback.
            let size = match shape {
                TerminalCursorShape::Underline => 25,
                TerminalCursorShape::Block | TerminalCursorShape::Bar => 99,
            };
            cursor_info::set(self.session.screen(), size, true)?;
        }
        Ok(())
    }
}

fn legacy_attributes(attrs: &CellAttrs, default: u16) -> u16 {
    // GNU `w32_face_attributes` (`src/w32console.c:830-861`): with
    // `lisp/term/w32console.el` active and VTP disabled, `tty-color-alist`
    // already defines VGA BGR indices (0..15: blue=1, red=4), so pass valid
    // realized indices directly into the Win32 attribute word without swapping
    // R/B bits. Invalid indices retain the default attribute nibble.
    let bits = |color: neomacs_display_protocol::TerminalColor| {
        let index = color.realized_pixel();
        (index < 16).then_some(index as u16)
    };
    // GNU reverses defaults first. Explicit foreground/background colors have
    // already been reversed during face realization and must not swap again.
    let mut foreground = default & 0x000f;
    let mut background = (default >> 4) & 0x000f;
    if attrs.inverse {
        std::mem::swap(&mut foreground, &mut background);
    }
    if let Some(color) = attrs.fg.and_then(bits) {
        foreground = color;
    }
    if let Some(color) = attrs.bg.and_then(bits) {
        background = color;
    }
    (default & 0xff00) | foreground | (background << 4)
}

/// GNU `w32_sys_ring_bell` (`src/w32fns.c:10278-10291`).
pub(crate) fn ring_bell() -> io::Result<()> {
    use windows_sys::Win32::System::Diagnostics::Debug::{Beep, MessageBeep as message_beep_sound};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONASTERISK, MB_ICONEXCLAMATION, MB_ICONHAND, MB_ICONQUESTION, MB_OK,
    };

    let system_sound = match message_beep() {
        MessageBeep::Tone => None,
        MessageBeep::Asterisk => Some(MB_ICONASTERISK),
        MessageBeep::Exclamation => Some(MB_ICONEXCLAMATION),
        MessageBeep::Hand => Some(MB_ICONHAND),
        MessageBeep::Question => Some(MB_ICONQUESTION),
        MessageBeep::Ok => Some(MB_OK),
        MessageBeep::Silent => return Ok(()),
    };
    // SAFETY: both functions take integers and keep nothing.
    let rang = unsafe {
        match system_sound {
            Some(sound) => message_beep_sound(sound),
            None => Beep(666, 100),
        }
    };
    if rang == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn draw_menu(col: usize, rows: &[MenuRow], cursor: MenuCursor) -> io::Result<()> {
    with_session(|session| {
        if session.vt {
            session
                .console()
                .write_char_buffer(&vt_menu(col, rows, cursor))?;
            return Ok(());
        }
        cursor_info::set(session.screen(), 99, false)?;
        let default_attributes =
            w32_console_legacy_char_attr().unwrap_or(session.original_attributes);
        let drawn = rows.iter().try_for_each(|MenuRow { row, text, attrs }| {
            session.move_to(*row, col)?;
            let console = session.console();
            console.set_text_attribute(legacy_attributes(attrs, default_attributes))?;
            console.write_char_buffer(text.as_bytes()).map(|_| ())
        });
        let restored = session.console().set_text_attribute(default_attributes);
        drawn.and(restored)?;
        match cursor {
            MenuCursor::Hidden => Ok(()),
            MenuCursor::HiddenAt { row, col } => session.move_to(row, col),
        }
    })
}

/// The bytes that draw a menu on a console that processes escape sequences.
fn vt_menu(col: usize, rows: &[MenuRow], cursor: MenuCursor) -> Vec<u8> {
    let caps = TtyAttributeCapabilities::full_with_color_cells(16_777_216);
    let mut bytes = b"\x1b[?25l".to_vec();
    let goto = |row: usize, col: usize| format!("\x1b[{};{}H", row + 1, col + 1).into_bytes();
    for MenuRow { row, text, attrs } in rows {
        bytes.extend(goto(*row, col));
        encode_cells_with(&super::menu_cells(text, *attrs), &caps, |part| match part {
            CellOutput::Control(part) | CellOutput::Text(part) => bytes.extend_from_slice(part),
        });
    }
    if let MenuCursor::HiddenAt { row, col } = cursor {
        bytes.extend(goto(row, col));
    }
    bytes
}

#[cfg(test)]
#[path = "tty_output_windows/tests/tty_output_windows_test.rs"]
mod tests;

// Keep the two missing crossterm operations together. No raw handle escapes
// this adapter, and ScreenBuffer keeps it alive for each synchronous call.
mod cursor_info {
    use super::*;
    use windows_sys::Win32::System::Console::{CONSOLE_CURSOR_INFO, SetConsoleCursorInfo};

    pub(super) fn set(screen: &ScreenBuffer, size: u32, visible: bool) -> io::Result<()> {
        if !(1..=100).contains(&size) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cursor height must be 1..=100",
            ));
        }
        let info = CONSOLE_CURSOR_INFO {
            dwSize: size,
            bVisible: i32::from(visible),
        };
        // SAFETY: the borrowed screen owns a live console handle. `info` is
        // initialized and lives through the call; Windows retains no pointer.
        if unsafe { SetConsoleCursorInfo((*screen.handle()).cast(), &info) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    #[cfg(test)]
    pub(super) fn get(screen: &ScreenBuffer) -> io::Result<(u32, bool)> {
        let mut info = CONSOLE_CURSOR_INFO {
            dwSize: 0,
            bVisible: 0,
        };
        // SAFETY: live borrowed handle and writable, correctly sized output.
        if unsafe {
            windows_sys::Win32::System::Console::GetConsoleCursorInfo(
                (*screen.handle()).cast(),
                &mut info,
            )
        } == 0
        {
            Err(io::Error::last_os_error())
        } else {
            Ok((info.dwSize, info.bVisible != 0))
        }
    }
}

mod console_info {
    use super::*;
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
    };

    pub(super) fn window_size_cells(handle: HANDLE) -> io::Result<(u32, u32)> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::from_raw_os_error(6)); // ERROR_INVALID_HANDLE
        }
        // SAFETY: `CONSOLE_SCREEN_BUFFER_INFO` is a plain Win32 C struct.
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `handle` is borrowed for this synchronous call and `info` is
        // valid writable storage; Windows retains no pointer after return.
        if unsafe { GetConsoleScreenBufferInfo(handle, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let window = info.srWindow;
        Ok(tty_init::console_window_rect_cells(
            window.Left,
            window.Top,
            window.Right,
            window.Bottom,
        ))
    }

    pub(super) fn std_output_window_size_cells() -> io::Result<(u32, u32)> {
        // SAFETY: `GetStdHandle` returns a borrowed process standard handle
        // that must not be closed.
        let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        window_size_cells(handle)
    }
}
