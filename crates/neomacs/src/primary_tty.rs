//! The screen of the terminal Neomacs was started on.
use std::cell::RefCell;
use std::rc::Rc;

use neomacs_display_protocol::menu::TerminalMenuPicture;
use neomacs_display_runtime::backend::tty::rif::TtyRif;

/// Redisplay and the menus draw on one screen, both on the evaluator's thread.
/// The screen exists once redisplay is installed.
#[derive(Clone, Default)]
pub struct PrimaryTtyScreen(Rc<RefCell<Option<TtyRif>>>);

impl PrimaryTtyScreen {
    pub(crate) fn install(&self, rif: TtyRif) {
        *self.0.borrow_mut() = Some(rif);
    }

    /// Nil before redisplay is installed. RUN must not call Lisp, which could
    /// draw on the screen again.
    pub(crate) fn with<R>(&self, run: impl FnOnce(&mut TtyRif) -> R) -> Option<R> {
        self.0.borrow_mut().as_mut().map(run)
    }

    pub(crate) fn show_menu(&self, picture: &TerminalMenuPicture) -> Result<(), String> {
        self.with(|rif| {
            rif.show_menu(picture, |runs| {
                super::tty_output::draw_menu(runs, picture.cursor)
            })
        })
        .ok_or("the terminal has no screen yet")?
        .map_err(|error| format!("failed to draw the menu: {error}"))
    }

    pub(crate) fn close_menu(&self) {
        self.with(TtyRif::close_menu);
    }
}
