//! Additional text-terminal sessions opened by `make-terminal-frame`.
//!
//! The VM owns Lisp, frame, and terminal identity. This module owns the
//! platform session registry behind `(tty . DEVICE)` requests; Unix termios,
//! raw input, and PTY handling live in `secondary_tty/unix.rs`, while non-Unix
//! targets compile against an unconstructible `Infallible` session backend.

use std::cfg_select;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use neomacs_display_protocol::bell::BellStyle;
use neovm_core::emacs_core::eval::QuitRequest;
use neovm_core::emacs_core::terminal::pure::{
    OpenedTtyFrameHost, TerminalHost, TtyFrameHostFactory, TtyFrameOpenRequest,
};
use neovm_core::host_input::HostInputPublisher;

use super::frame_layout;

cfg_select! {
    unix => {
        #[path = "secondary_tty/unix.rs"]
        mod platform;
    }
    _ => {
        #[path = "secondary_tty/unsupported.rs"]
        mod platform;
    }
}

use platform::SecondaryTtySession;
#[cfg(all(test, target_os = "linux"))]
use platform::TtyDevice;
#[cfg(all(test, unix))]
use platform::{MAX_SECONDARY_TTY_CELLS, bounded_tty_size};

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
        for (terminal_id, mut session) in sessions {
            let reset_strings = reset_strings_for(terminal_id);
            let _ = session.suspend(&reset_strings);
            drop(session);
        }
    }

    pub fn render_selected(&self, eval: &mut neovm_core::emacs_core::Context) -> bool {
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
        if let Some((root, children)) = presentations {
            session.render_presentation(eval, &root, &children);
        }
        true
    }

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

    fn ring_bell(&self, terminal_id: u64, style: BellStyle) -> Result<(), String> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "secondary TTY registry poisoned".to_string())?;
        sessions
            .get_mut(&terminal_id)
            .ok_or_else(|| "TTY terminal host unavailable".to_string())?
            .ring_bell(style)
    }

    /// GNU `get_tty_size` on this terminal's fd. `(0, 0)` is a failed ioctl
    /// or a real 0×0. `None` means this registry has no session for the id.
    fn winsize_cells(&self, terminal_id: u64) -> Option<(u32, u32)> {
        let sessions = self.sessions.lock().ok()?;
        let session = sessions.get(&terminal_id)?;
        Some(session.winsize_cells())
    }

    fn remove(&self, terminal_id: u64, reset_strings: &[u8]) -> Result<(), String> {
        let session = self
            .sessions
            .lock()
            .map_err(|_| "secondary TTY registry poisoned".to_string())?
            .remove(&terminal_id);
        match session {
            Some(mut session) => {
                let _ = session.suspend(reset_strings);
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

    fn ring_bell(&mut self, style: BellStyle) -> Result<(), String> {
        self.registry.ring_bell(self.terminal_id, style)
    }

    fn tty_winsize_cells(&mut self) -> Option<(u32, u32)> {
        self.registry.winsize_cells(self.terminal_id)
    }
}

#[cfg(test)]
#[path = "tests/secondary_tty_test.rs"]
mod secondary_tty_test;
