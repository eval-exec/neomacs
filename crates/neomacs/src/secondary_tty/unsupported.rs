//! Unconstructible secondary TTY session for non-Unix targets (e.g. Windows).
//!
//! Wrapping [`std::convert::Infallible`] proves at compile time that no
//! [`SecondaryTtySession`] can exist on targets without POSIX TTY devices.

use std::convert::Infallible;

use neovm_core::emacs_core::eval::QuitRequest;
use neovm_core::emacs_core::terminal::pure::{TtyFrameOpenRequest, TtyFrameSize};
use neovm_core::host_input::HostInputPublisher;

const UNSUPPORTED_MSG: &str = "additional text terminals are not supported on this platform";

pub(super) struct SecondaryTtySession(Infallible);

impl SecondaryTtySession {
    pub(super) fn erase_char(&self) -> u8 {
        match self.0 {}
    }

    pub(super) fn open(
        _request: &TtyFrameOpenRequest,
        _input_tx: HostInputPublisher,
        _quit_requested: QuitRequest,
    ) -> Result<
        (
            Self,
            TtyFrameSize,
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities,
        ),
        String,
    > {
        Err(UNSUPPORTED_MSG.to_string())
    }

    pub(super) fn render_presentation(
        &mut self,
        _eval: &mut neovm_core::emacs_core::Context,
        _root: &neomacs_display_protocol::SealedFramePresentation,
        _children: &[neomacs_display_protocol::SealedFramePresentation],
    ) {
        match self.0 {}
    }

    pub(super) fn suspend(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
        match self.0 {}
    }

    pub(super) fn resume(&mut self, _set_strings: &[u8]) -> Result<(), String> {
        match self.0 {}
    }

    pub(super) fn write(&mut self, _bytes: &[u8]) -> Result<(), String> {
        match self.0 {}
    }

    pub(super) fn ring_bell(
        &mut self,
        _style: neomacs_display_protocol::bell::BellStyle,
    ) -> Result<(), String> {
        match self.0 {}
    }

    pub(super) fn winsize_cells(&self) -> (u32, u32) {
        match self.0 {}
    }
}
