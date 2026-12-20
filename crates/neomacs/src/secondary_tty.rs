//! Additional text-terminal sessions opened by `make-terminal-frame`.
//!
//! The VM owns Lisp, frame, and terminal identity. This module owns the Unix
//! resources behind one explicit `(tty . DEVICE)` request: file descriptors,
//! termios state, raw input, terminal-size observation, and one `TtyRif`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use neovm_core::emacs_core::eval::{
    DisplayTerminalId, QuitDisposition, QuitInputSource, QuitRequest,
};
use neovm_core::emacs_core::terminal::pure::{
    OpenedTtyFrameHost, TerminalHost, TtyFrameHostFactory, TtyFrameOpenRequest, TtyFrameSize,
};
use neovm_core::host_input::HostInputPublisher;
use neovm_core::keyboard::InputEvent;

use super::frame_layout;

#[derive(Clone, Default)]
pub struct SecondaryTtyRegistry {
    sessions: Arc<Mutex<HashMap<u64, SecondaryTtySession>>>,
}

impl SecondaryTtyRegistry {
    /// Restore every attached client's terminal before daemon exit or exec.
    /// Drop sessions outside the registry lock: their readers must be joined.
    pub fn close_all(&self) {
        self.close_all_with(|_| Vec::new());
    }

    /// Restore every attached client's terminal, emitting each terminal's
    /// `tty-mode-reset-strings` before closing it.
    pub fn close_all_with(&self, mut reset_strings_for: impl FnMut(u64) -> Vec<u8>) {
        let sessions = {
            let mut registry = self
                .sessions
                .lock()
                .expect("secondary TTY registry poisoned");
            std::mem::take(&mut *registry)
        };
        #[cfg(unix)]
        for (terminal_id, mut session) in sessions {
            let reset_strings = reset_strings_for(terminal_id);
            let _ = session.suspend(&reset_strings);
            drop(session);
        }
        #[cfg(not(unix))]
        {
            let _ = &mut reset_strings_for;
            drop(sessions);
        }
    }

    pub fn render_selected(&self, eval: &mut neovm_core::emacs_core::Context) -> bool {
        #[cfg(not(unix))]
        {
            let _ = eval;
            return false;
        }
        #[cfg(unix)]
        {
            self.render_selected_unix(eval)
        }
    }

    #[cfg(unix)]
    fn render_selected_unix(&self, eval: &mut neovm_core::emacs_core::Context) -> bool {
        use std::os::fd::AsRawFd;

        let Some((terminal_id, is_tty)) = eval.frame_manager().selected_frame().map(|frame| {
            (
                frame.terminal_id(),
                frame.effective_window_system().is_none(),
            )
        }) else {
            return false;
        };
        if !is_tty
            || !self
                .sessions
                .lock()
                .expect("secondary TTY registry poisoned")
                .contains_key(&terminal_id)
        {
            return false;
        }

        let presentations = frame_layout::run_tty_layout_tree_with_auto_hscroll(eval);
        let mut sessions = self
            .sessions
            .lock()
            .expect("secondary TTY registry poisoned");
        let Some(session) = sessions.get_mut(&terminal_id) else {
            return true;
        };
        if session.device.is_active()
            && let Some((root, children)) = presentations
        {
            // Track the terminal's live size like the primary TTY does; a grid
            // left at the size seen at open clips every cell past it.
            let root_id = neovm_core::window::FrameId(root.frame_placement.frame().get());
            let mut pty_resized = false;
            if let Some(size) = query_size(session.device.file.as_raw_fd()) {
                let pty_size = (size.columns() as usize, size.rows() as usize);
                if pty_size != session.last_pty_size {
                    session.last_pty_size = pty_size;
                    pty_resized = true;
                }
            }
            let (target_cols, target_rows) = if pty_resized {
                session.last_pty_size
            } else {
                eval.frame_manager()
                    .get(root_id)
                    .and_then(|frame| frame.tty_device_size)
                    .map_or(session.last_pty_size, |dev| {
                        (dev.cols as usize, dev.rows as usize)
                    })
            };
            if session.rif.width() != target_cols || session.rif.height() != target_rows {
                session.rif.resize(target_cols, target_rows);
            }
            // This terminal's session mutex protects only its native renderer;
            // Lisp redraw obligations stay on the exclusively borrowed Context.
            let mut full_redraw = eval.gnu_take_tty_frame_redraw(root_id);
            for child in &children {
                full_redraw |= eval.gnu_take_tty_frame_redraw(neovm_core::window::FrameId(
                    child.frame_placement.frame().get(),
                ));
            }
            if full_redraw {
                session.rif.force_redraw();
            }
            let very_visible = frame_layout::very_visible_cursor(eval);
            frame_layout::run_tty_rif_redisplay_to(
                &mut session.rif,
                &root,
                &children,
                &mut session.device.file,
                &session.device.capabilities,
                very_visible,
            );
        }
        true
    }

    #[cfg(unix)]
    fn suspend(&self, terminal_id: u64, reset_strings: &[u8]) -> Result<(), String> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "secondary TTY registry poisoned".to_string())?;
        sessions
            .get_mut(&terminal_id)
            .ok_or_else(|| "TTY terminal host unavailable".to_string())?
            .suspend(reset_strings)
    }

    #[cfg(not(unix))]
    fn suspend(&self, _terminal_id: u64, _reset_strings: &[u8]) -> Result<(), String> {
        Err("additional text terminals are not supported on this platform".to_string())
    }

    #[cfg(unix)]
    fn resume(&self, terminal_id: u64, set_strings: &[u8]) -> Result<(), String> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "secondary TTY registry poisoned".to_string())?;
        sessions
            .get_mut(&terminal_id)
            .ok_or_else(|| "TTY terminal host unavailable".to_string())?
            .resume(set_strings)
    }

    #[cfg(not(unix))]
    fn resume(&self, _terminal_id: u64, _set_strings: &[u8]) -> Result<(), String> {
        Err("additional text terminals are not supported on this platform".to_string())
    }

    #[cfg(unix)]
    fn write(&self, terminal_id: u64, bytes: &[u8]) -> Result<(), String> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "secondary TTY registry poisoned".to_string())?;
        sessions
            .get_mut(&terminal_id)
            .ok_or_else(|| "TTY terminal host unavailable".to_string())?
            .write(bytes)
    }

    #[cfg(not(unix))]
    fn write(&self, _terminal_id: u64, _bytes: &[u8]) -> Result<(), String> {
        Err("additional text terminals are not supported on this platform".to_string())
    }

    /// GNU `get_tty_size` on this terminal's fd. `(0, 0)` is a failed ioctl
    /// or a real 0×0. `None` means this registry has no session for the id.
    #[cfg(unix)]
    fn winsize_cells(&self, terminal_id: u64) -> Option<(u32, u32)> {
        use std::os::fd::AsRawFd;
        let sessions = self.sessions.lock().ok()?;
        let session = sessions.get(&terminal_id)?;
        Some(raw_winsize(session.device.file.as_raw_fd()))
    }

    #[cfg(not(unix))]
    fn winsize_cells(&self, _terminal_id: u64) -> Option<(u32, u32)> {
        None
    }

    fn remove(&self, terminal_id: u64, reset_strings: &[u8]) -> Result<(), String> {
        let session = self
            .sessions
            .lock()
            .map_err(|_| "secondary TTY registry poisoned".to_string())?
            .remove(&terminal_id);
        match session {
            Some(mut session) => {
                #[cfg(unix)]
                let _ = session.suspend(reset_strings);
                #[cfg(not(unix))]
                let _ = reset_strings;
                drop(session);
                Ok(())
            }
            None => Err("TTY terminal host unavailable".to_string()),
        }
    }
}

pub struct SecondaryTtyFactory {
    registry: SecondaryTtyRegistry,
    input_tx: HostInputPublisher,
    quit_requested: QuitRequest,
    /// Installed once, after the first successful `open_tty`, so batch startup
    /// does not build a display runtime before any terminal exists.
    deferred_redisplay: Option<Box<dyn FnOnce(&mut neovm_core::emacs_core::eval::Context)>>,
}

impl SecondaryTtyFactory {
    pub fn new(
        registry: SecondaryTtyRegistry,
        input_tx: HostInputPublisher,
        quit_requested: QuitRequest,
    ) -> Self {
        Self {
            registry,
            input_tx,
            quit_requested,
            deferred_redisplay: None,
        }
    }

    /// Batch `make-terminal-frame` arms redisplay only after this factory opens
    /// a device. Interactive and daemon sessions install redisplay up front and
    /// leave this empty.
    pub fn defer_redisplay_until_open(
        &mut self,
        install: Box<dyn FnOnce(&mut neovm_core::emacs_core::eval::Context)>,
    ) {
        self.deferred_redisplay = Some(install);
    }
}

impl TtyFrameHostFactory for SecondaryTtyFactory {
    fn take_deferred_redisplay(
        &mut self,
    ) -> Option<Box<dyn FnOnce(&mut neovm_core::emacs_core::eval::Context)>> {
        self.deferred_redisplay.take()
    }

    fn open_tty(&mut self, request: TtyFrameOpenRequest) -> Result<OpenedTtyFrameHost, String> {
        #[cfg(unix)]
        {
            let (session, size, attributes) = SecondaryTtySession::open(
                &request,
                self.input_tx.clone(),
                self.quit_requested.clone(),
            )?;
            let terminal_id = request.terminal_id();
            // Read the terminal's ERASE byte before the session moves into the
            // registry; the evaluator publishes it for this frame.
            let erase_char = session.erase_char();
            let mut sessions = self
                .registry
                .sessions
                .lock()
                .map_err(|_| "secondary TTY registry poisoned".to_string())?;
            if let std::collections::hash_map::Entry::Vacant(entry) = sessions.entry(terminal_id) {
                entry.insert(session);
            } else {
                return Err(format!("terminal {terminal_id} is already open"));
            }
            Ok(OpenedTtyFrameHost::new(
                size,
                attributes,
                erase_char,
                Box::new(SecondaryTtyHost {
                    registry: self.registry.clone(),
                    terminal_id,
                }),
            ))
        }
        #[cfg(not(unix))]
        {
            let _ = request;
            Err("additional text terminals are not supported on this platform".to_string())
        }
    }
}

struct SecondaryTtyHost {
    registry: SecondaryTtyRegistry,
    terminal_id: u64,
}

impl TerminalHost for SecondaryTtyHost {
    fn suspend_tty(&mut self, reset_strings: &[u8]) -> Result<(), String> {
        self.registry.suspend(self.terminal_id, reset_strings)
    }

    fn resume_tty(&mut self, set_strings: &[u8]) -> Result<(), String> {
        self.registry.resume(self.terminal_id, set_strings)
    }

    fn delete_terminal(&mut self, reset_strings: &[u8]) -> Result<(), String> {
        self.registry.remove(self.terminal_id, reset_strings)
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.registry.write(self.terminal_id, bytes)
    }

    fn tty_winsize_cells(&mut self) -> Option<(u32, u32)> {
        self.registry.winsize_cells(self.terminal_id)
    }
}

struct SecondaryTtySession {
    #[cfg(unix)]
    device: TtyDevice,
    #[cfg(unix)]
    rif: neomacs_display_runtime::backend::tty::rif::TtyRif,
    #[cfg(unix)]
    last_pty_size: (usize, usize),
    #[cfg(unix)]
    stop: Arc<AtomicBool>,
    #[cfg(unix)]
    paused: Arc<AtomicBool>,
    #[cfg(unix)]
    reader: Option<std::thread::JoinHandle<()>>,
}

/// One opened terminal and the mode snapshot required to put it back exactly
/// as we found it.  Constructing this type means restoration is now mandatory:
/// setup errors and panics take the same cleanup path as normal deletion.
#[cfg(unix)]
struct TtyDevice {
    file: std::fs::File,
    original_termios: rustix::termios::Termios,
    /// `c_cc[VERASE]` from the modes saved before raw mode, which is what GNU
    /// publishes as `tty-erase-char` for this terminal (src/sysdep.c:1130).
    erase_char: u8,
    active: bool,
    capabilities: super::tty_output::Capabilities,
}

#[cfg(unix)]
impl TtyDevice {
    fn open(path: &str, mut capabilities: super::tty_output::Capabilities) -> Result<Self, String> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;

        #[expect(
            clippy::disallowed_methods,
            reason = "Daemon/TTY lock, log, or device open; not published content."
        )]
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(path)
            .map_err(|error| format!("cannot open {path}: {error}"))?;
        capabilities
            .attach(&file)
            .map_err(|error| error.to_string())?;
        // Keep capture and restoration in the same termios representation:
        // libc may canonicalize baud aliases that the kernel preserves.
        let original_termios = rustix::termios::tcgetattr(&file)
            .map_err(|error| format!("cannot read terminal modes for {path}: {error}"))?;
        let erase_char = original_termios.special_codes[rustix::termios::SpecialCodeIndex::VERASE];
        set_raw_mode(&file, &original_termios)?;

        // From this point onward every `?` drops an active TtyDevice and thus
        // restores termios.  This closes the partial-initialization hole.
        let mut device = Self {
            file,
            original_termios,
            erase_char,
            active: true,
            capabilities,
        };
        let height = query_size(device.file.as_raw_fd()).map_or(24, |size| size.rows() as usize);
        device
            .capabilities
            .enter(height)
            .write_to(&mut device.file, &device.capabilities)
            .map_err(|error| format!("cannot initialize {path}: {error}"))?;
        Ok(device)
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn suspend(&mut self, reset_strings: &[u8]) -> Result<(), String> {
        if !self.active {
            return Ok(());
        }
        let leave_result = self
            .capabilities
            .leave_with(reset_strings)
            .write_to(&mut self.file, &self.capabilities)
            .map_err(|error| format!("cannot suspend TTY renderer: {error}"));
        // Mirror GNU `reset_sys_modes` (`src/sysdep.c:1536`) by draining output
        // before restoring termios on non-macOS Unix. On macOS (XNU), `tcdrain`
        // on a PTY slave blocks until the master consumes queued output, which
        // wedges teardown if a secondary client stops reading.
        #[cfg(not(target_os = "macos"))]
        {
            use std::os::fd::AsRawFd;
            loop {
                // SAFETY: `self.file` owns a live TTY descriptor.
                let rc = unsafe { libc::tcdrain(self.file.as_raw_fd()) };
                if rc == 0
                    || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    break;
                }
            }
        }
        let restore_result = rustix::termios::tcsetattr(
            &self.file,
            rustix::termios::OptionalActions::Now,
            &self.original_termios,
        )
        .map(|()| self.active = false)
        .map_err(|error| format!("cannot restore terminal modes: {error}"));
        leave_result.and(restore_result)
    }

    fn resume(&mut self, set_strings: &[u8]) -> Result<(), String> {
        use std::os::fd::AsRawFd;

        if self.active {
            return Ok(());
        }
        set_raw_mode(&self.file, &self.original_termios)?;
        self.active = true;
        let height = query_size(self.file.as_raw_fd()).map_or(24, |size| size.rows() as usize);
        if let Err(error) = self
            .capabilities
            .enter_with(height, set_strings)
            .write_to(&mut self.file, &self.capabilities)
        {
            let _ = self.suspend(&[]);
            return Err(format!("cannot resume TTY renderer: {error}"));
        }
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for TtyDevice {
    fn drop(&mut self) {
        let _ = self.suspend(&[]);
    }
}

#[cfg(unix)]
impl SecondaryTtySession {
    /// This terminal's ERASE byte, as read from the modes saved at open.
    fn erase_char(&self) -> u8 {
        self.device.erase_char
    }

    fn open(
        request: &TtyFrameOpenRequest,
        input_tx: HostInputPublisher,
        quit_requested: QuitRequest,
    ) -> Result<
        (
            Self,
            TtyFrameSize,
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities,
        ),
        String,
    > {
        use std::os::unix::fs::OpenOptionsExt;

        super::terminal_capabilities::check_terminal_powerful_enough(request.terminal_type())?;
        let capabilities = super::tty_output::Capabilities::load(request.terminal_type())?;
        let device = TtyDevice::open(request.device(), capabilities)?;

        let size = query_size(std::os::fd::AsRawFd::as_raw_fd(&device.file)).unwrap_or_else(|| {
            TtyFrameSize::new(80, 25).expect("fallback TTY dimensions are non-zero")
        });
        let attributes = super::tty_init::tty_attribute_capabilities(
            &std::env::var("COLORTERM").unwrap_or_default(),
            request.terminal_type(),
            super::terminal_capabilities::open_terminal_capability_database,
        );
        let term_caps = super::terminal_capabilities::term_caps_for_term(request.terminal_type())
            .unwrap_or_else(|| {
                neomacs_display_runtime::backend::tty::rif::TermCaps::unknown_terminal()
            });
        let rif = neomacs_display_runtime::backend::tty::rif::TtyRif::new_with_caps(
            size.columns() as usize,
            size.rows() as usize,
            term_caps,
        );
        // Input has its own nonblocking open-file description.  A `dup`/clone
        // would share O_NONBLOCK with renderer output and could make redraws
        // fail spuriously; a blocking reader could hang terminal teardown.
        #[expect(
            clippy::disallowed_methods,
            reason = "Daemon/TTY lock, log, or device open; not published content."
        )]
        let input = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(request.device())
            .map_err(|error| format!("cannot open input for {}: {error}", request.device()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let reader_stop = Arc::clone(&stop);
        let reader_paused = Arc::clone(&paused);
        let target = SecondaryTtyInputTarget::from(request);
        let reader = std::thread::Builder::new()
            .name(format!("tty-input-{}", target.frame.0))
            .spawn(move || {
                read_secondary_tty(
                    input,
                    target,
                    size,
                    input_tx,
                    quit_requested,
                    reader_stop,
                    reader_paused,
                );
            })
            .map_err(|error| format!("cannot start TTY input reader: {error}"))?;

        Ok((
            Self {
                device,
                rif,
                last_pty_size: (size.columns() as usize, size.rows() as usize),
                stop,
                paused,
                reader: Some(reader),
            },
            size,
            attributes,
        ))
    }

    fn suspend(&mut self, reset_strings: &[u8]) -> Result<(), String> {
        self.paused.store(true, Ordering::Release);
        self.device.suspend(reset_strings)
    }

    fn resume(&mut self, set_strings: &[u8]) -> Result<(), String> {
        if self.device.is_active() {
            return Ok(());
        }
        self.device.resume(set_strings)?;
        self.rif.force_redraw();
        self.paused.store(false, Ordering::Release);
        Ok(())
    }

    /// Raw unbuffered terminal output, GNU's `fwrite`+`fflush` on
    /// `tty->output' (src/dispnew.c:6838-6843): this terminal's own device,
    /// never the primary stdout.
    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        use std::io::Write as _;
        self.device
            .file
            .write_all(bytes)
            .and_then(|()| self.device.file.flush())
            .map_err(|error| format!("cannot write to the terminal: {error}"))
    }
}

#[cfg(unix)]
impl Drop for SecondaryTtySession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        // TtyDevice's Drop is the single mandatory terminal-restoration path.
    }
}

#[cfg(unix)]
fn set_raw_mode(file: &std::fs::File, original: &rustix::termios::Termios) -> Result<(), String> {
    let mut raw = original.clone();
    raw.make_raw();
    rustix::termios::tcsetattr(file, rustix::termios::OptionalActions::Now, &raw)
        .map_err(|error| format!("cannot set raw terminal modes: {error}"))
}

/// Most cells one client terminal may make the daemon allocate. A PTY accepts
/// any 16-bit winsize, and each renderer grid holds `columns * rows` cells, so
/// an unbounded 65535x65535 report from one client would exhaust the daemon
/// every other frame lives in. 2^20 cells still covers an 8K display at a
/// 5x10-pixel font (1536x432).
#[cfg(unix)]
const MAX_SECONDARY_TTY_CELLS: u32 = 1 << 20;

/// The size one client terminal is driven at: its reported winsize, with rows
/// reduced until the grid fits [`MAX_SECONDARY_TTY_CELLS`]. Opening, resize
/// events, and the renderer all read sizes through here, so the frame and its
/// grid always agree.
#[cfg(unix)]
fn bounded_tty_size(columns: u32, rows: u32) -> Option<TtyFrameSize> {
    let columns = columns.min(MAX_SECONDARY_TTY_CELLS);
    let rows = rows.min(MAX_SECONDARY_TTY_CELLS / columns.max(1));
    TtyFrameSize::new(columns, rows)
}

/// Unclamped `TIOCGWINSZ`. Failure and a successful 0×0 are both `(0, 0)`.
#[cfg(unix)]
fn raw_winsize(fd: std::os::fd::RawFd) -> (u32, u32) {
    let mut size = unsafe { std::mem::zeroed::<libc::winsize>() };
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut size) } == 0 {
        (u32::from(size.ws_col), u32::from(size.ws_row))
    } else {
        (0, 0)
    }
}

#[cfg(unix)]
fn query_size(fd: std::os::fd::RawFd) -> Option<TtyFrameSize> {
    let mut size = unsafe { std::mem::zeroed::<libc::winsize>() };
    (unsafe { libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut size) } == 0)
        .then(|| bounded_tty_size(u32::from(size.ws_col), u32::from(size.ws_row)))
        .flatten()
}

/// Input routing identities originate in the validated terminal-open request.
/// Kept together across the reader thread; conversions to wire integers happen
/// only while constructing the evaluator event.
#[cfg(unix)]
#[derive(Clone, Copy)]
struct SecondaryTtyInputTarget {
    frame: neovm_core::window::FrameId,
    terminal: SecondaryInputTerminalId,
}

#[cfg(unix)]
#[derive(Clone, Copy)]
struct SecondaryInputTerminalId(u64);

#[cfg(unix)]
impl From<&TtyFrameOpenRequest> for SecondaryTtyInputTarget {
    fn from(request: &TtyFrameOpenRequest) -> Self {
        Self {
            frame: request.frame_id(),
            terminal: SecondaryInputTerminalId(request.terminal_id()),
        }
    }
}

#[cfg(unix)]
fn read_secondary_tty(
    input: std::fs::File,
    target: SecondaryTtyInputTarget,
    initial_size: TtyFrameSize,
    input_tx: HostInputPublisher,
    quit_requested: QuitRequest,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
) {
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    let fd = input.as_raw_fd();
    let mut last_size = initial_size;
    // Publish a size change ahead of anything read after it. False once the
    // receiver is gone.
    let publish_resize = |last_size: &mut TtyFrameSize| {
        let Some(size) = query_size(fd).filter(|size| *size != *last_size) else {
            return true;
        };
        *last_size = size;
        publish_input(
            &input_tx,
            InputEvent::Resize {
                width: size.columns(),
                height: size.rows(),
                scale_factor: 1.0,
                emacs_frame_id: target.frame.0,
            },
        ) != super::input_bridge::HostInputDelivery::ReceiverClosed
    };
    while !stop.load(Ordering::Acquire) {
        if paused.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        if !publish_resize(&mut last_size) {
            return;
        }

        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: input owns fd for this loop, and pollfd is one initialized
        // record whose address remains valid for the blocking call.
        let result = unsafe { libc::poll(&mut pollfd, 1, 50) };
        if result < 0 {
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return;
            }
            continue;
        }
        if result == 0 || pollfd.revents & libc::POLLIN == 0 {
            if pollfd.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
                let _ = publish_input(
                    &input_tx,
                    InputEvent::TtyHangup {
                        terminal_id: target.terminal.0,
                    },
                );
                return;
            }
            continue;
        }
        // A resize and the keys typed after it can land in one poll wait;
        // re-query here so the frame has its new size before those keys run.
        if !publish_resize(&mut last_size) {
            return;
        }
        let mut bytes = [0u8; 4095];
        // SAFETY: input owns a readable fd; the initialized writable array
        // spans exactly bytes.len() bytes and lives through this call.
        let read = unsafe { libc::read(fd, bytes.as_mut_ptr().cast(), bytes.len()) };
        if read == 0 {
            let _ = publish_input(
                &input_tx,
                InputEvent::TtyHangup {
                    terminal_id: target.terminal.0,
                },
            );
            return;
        }
        if read < 0 {
            let kind = std::io::Error::last_os_error().kind();
            if matches!(
                kind,
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ) {
                continue;
            }
            let _ = publish_input(
                &input_tx,
                InputEvent::TtyHangup {
                    terminal_id: target.terminal.0,
                },
            );
            return;
        }
        if stop.load(Ordering::Acquire) {
            continue;
        }
        let event = InputEvent::raw_tty_bytes_for_terminal(
            bytes[..read as usize].to_vec(),
            target.terminal.0,
        );
        // GNU's store-time check (`src/keyboard.c:3790-3812`): while input is
        // locked to another keyboard, this terminal's quit character is
        // ordinary input, which the evaluator queues on its keyboard.
        let quit_char = quit_requested.quit_char();
        let disposition = if event.is_quit_input(quit_char) {
            quit_requested.quit_disposition(QuitInputSource::Terminal(DisplayTerminalId::new(
                target.terminal.0,
            )))
        } else {
            QuitDisposition::Interrupt
        };
        let (quit_count, remainder) = match disposition {
            QuitDisposition::Interrupt => event.intercept_quit_char(quit_char),
            QuitDisposition::QueueForKeyboard => (0, Some(event)),
        };
        if quit_count != 0 {
            quit_requested.request_n(quit_count);
        }
        if let Some(event) = remainder
            && publish_input(&input_tx, event)
                == super::input_bridge::HostInputDelivery::ReceiverClosed
        {
            return;
        }
        if quit_count != 0
            && super::input_bridge::finish_host_input_publication(input_tx.notify_wake())
                == super::input_bridge::HostInputDelivery::ReceiverClosed
        {
            return;
        }
    }
}

#[cfg(unix)]
fn publish_input(
    input_tx: &HostInputPublisher,
    event: InputEvent,
) -> super::input_bridge::HostInputDelivery {
    super::input_bridge::finish_host_input_publication(input_tx.send(event))
}

#[cfg(test)]
#[path = "tests/secondary_tty_test.rs"]
mod secondary_tty_test;
