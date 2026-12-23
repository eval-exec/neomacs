//! GNU's store-time quit check for input producers.
//!
//! GNU decides what a typed quit character does when the event is stored
//! (`kbd_buffer_store_buffered_event`, `src/keyboard.c:3786-3811`): while
//! input is locked to one keyboard (`single_kboard`), a quit character typed
//! on another keyboard does not interrupt the running command; it replaces
//! that keyboard's queued input and is read once the lock is released.
//! Neomacs stores events on its input threads, which cannot see the
//! evaluator's keyboard state, so the evaluator publishes the part of it
//! that decides this, and each producer asks before raising a quit.
//!
//! Two pieces decide it, published separately because they change at
//! different times:
//!
//! - the lock, [`KeyboardQuitOwner`], which the evaluator publishes on every
//!   change of its input lock (every command takes the lock);
//! - which terminal each frame is on (GNU `FRAME_KBOARD`), a
//!   [`FrameTerminals`] table the frame manager keeps current as frames are
//!   made, moved to a terminal and deleted.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use crate::display_vocab::{DisplayTerminalId, FrameId};

/// Where a typed quit character came from, as its producer knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitInputSource {
    /// A text terminal's own input; its reader knows the terminal.
    Terminal(DisplayTerminalId),
    /// An event naming a frame, GNU's `event->frame_or_window`.
    Frame(FrameId),
}

/// Whose quit character interrupts the running command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyboardQuitOwner {
    /// GNU's any-kboard state: every keyboard's.
    #[default]
    AnyKeyboard,
    /// GNU's single-kboard state: only this terminal's keyboard's.
    Keyboard(DisplayTerminalId),
}

/// What a producer does with a typed quit character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitDisposition {
    /// Raise the quit request: GNU `handle_interrupt`.
    Interrupt,
    /// Store it as ordinary input; the evaluator queues it on its own
    /// keyboard in place of what that keyboard had queued.
    QueueForKeyboard,
}

/// Which terminal each live frame is on, shared between the frame manager,
/// which writes it, and the input producers, which read it.
///
/// Cloning shares the table.  A frame manager made on its own (tests,
/// tools) has a table no producer reads.
#[derive(Clone, Debug, Default)]
pub struct FrameTerminals(Arc<RwLock<HashMap<FrameId, DisplayTerminalId>>>);

impl FrameTerminals {
    /// Record that FRAME is on TERMINAL: a new frame, or one moved to the
    /// terminal opened for it.
    pub fn assign(&self, frame: FrameId, terminal: DisplayTerminalId) {
        self.0
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(frame, terminal);
    }

    /// Forget a deleted frame.
    pub fn forget(&self, frame: FrameId) {
        self.0
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&frame);
    }

    /// The terminal FRAME is on, if it is a live frame.
    pub fn terminal_of(&self, frame: FrameId) -> Option<DisplayTerminalId> {
        self.0
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&frame)
            .copied()
    }

    fn same_table(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The published lock and the frame table it is read against.
///
/// `locked` is raised only after `terminal` holds the locked keyboard's
/// terminal, so a reader that sees it raised reads a terminal some lock
/// published; any terminal it reads was the owner at some moment of the
/// race, as if the quit had been stored just before or after.
#[derive(Debug, Default)]
pub(super) struct KeyboardQuitGate {
    locked: AtomicBool,
    terminal: AtomicU64,
    frames: RwLock<FrameTerminals>,
}

impl KeyboardQuitGate {
    pub(super) fn disposition(&self, source: QuitInputSource) -> QuitDisposition {
        if !self.locked.load(Ordering::Acquire) {
            return QuitDisposition::Interrupt;
        }
        let owner = DisplayTerminalId::new(self.terminal.load(Ordering::Relaxed));
        let source = match source {
            QuitInputSource::Terminal(terminal) => Some(terminal),
            QuitInputSource::Frame(frame) => self
                .frames
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .terminal_of(frame),
        };
        match source {
            // A frame id that names no live frame (a GUI window before its
            // frame is adopted) has no keyboard to queue on; interrupting
            // keeps C-g able to stop the command.
            None => QuitDisposition::Interrupt,
            Some(terminal) if terminal == owner => QuitDisposition::Interrupt,
            Some(_) => QuitDisposition::QueueForKeyboard,
        }
    }

    /// Every command publishes, so this costs atomic stores only.
    pub(super) fn publish(&self, owner: KeyboardQuitOwner) {
        match owner {
            KeyboardQuitOwner::AnyKeyboard => self.locked.store(false, Ordering::Release),
            KeyboardQuitOwner::Keyboard(terminal) => {
                self.terminal.store(terminal.get(), Ordering::Relaxed);
                self.locked.store(true, Ordering::Release);
            }
        }
    }

    /// Read frames' terminals from FRAMES from now on.  The evaluator shares
    /// its frame manager's table, again whenever it replaces the manager.
    pub(super) fn share_frame_terminals(&self, frames: &FrameTerminals) {
        if self
            .frames
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .same_table(frames)
        {
            return;
        }
        *self
            .frames
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = frames.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: DisplayTerminalId = DisplayTerminalId::new(0);
    const AUXILIARY: DisplayTerminalId = DisplayTerminalId::new(7);
    const PRIMARY_FRAME: FrameId = FrameId(10);
    const AUXILIARY_FRAME: FrameId = FrameId(20);

    fn gate_with_frames() -> (KeyboardQuitGate, FrameTerminals) {
        let gate = KeyboardQuitGate::default();
        let frames = FrameTerminals::default();
        frames.assign(PRIMARY_FRAME, PRIMARY);
        frames.assign(AUXILIARY_FRAME, AUXILIARY);
        gate.share_frame_terminals(&frames);
        (gate, frames)
    }

    fn all_sources() -> [QuitInputSource; 4] {
        [
            QuitInputSource::Terminal(PRIMARY),
            QuitInputSource::Terminal(AUXILIARY),
            QuitInputSource::Frame(PRIMARY_FRAME),
            QuitInputSource::Frame(AUXILIARY_FRAME),
        ]
    }

    #[test]
    fn any_keyboard_lets_every_quit_interrupt() {
        let (gate, _frames) = gate_with_frames();
        for source in all_sources() {
            assert_eq!(gate.disposition(source), QuitDisposition::Interrupt);
        }
    }

    #[test]
    fn a_locked_out_keyboards_quit_is_queued() {
        let (gate, _frames) = gate_with_frames();
        gate.publish(KeyboardQuitOwner::Keyboard(PRIMARY));
        let dispositions = all_sources().map(|source| gate.disposition(source));
        assert_eq!(
            dispositions,
            [
                QuitDisposition::Interrupt,
                QuitDisposition::QueueForKeyboard,
                QuitDisposition::Interrupt,
                QuitDisposition::QueueForKeyboard,
            ]
        );
        assert_eq!(
            gate.disposition(QuitInputSource::Frame(FrameId(30))),
            QuitDisposition::Interrupt,
            "a frame id naming no live frame interrupts"
        );
    }

    #[test]
    fn a_terminal_opened_during_the_lock_is_locked_out() {
        let gate = KeyboardQuitGate::default();
        let frames = FrameTerminals::default();
        frames.assign(PRIMARY_FRAME, PRIMARY);
        gate.share_frame_terminals(&frames);
        gate.publish(KeyboardQuitOwner::Keyboard(PRIMARY));

        // `make-terminal-frame` while the lock is held.
        frames.assign(AUXILIARY_FRAME, AUXILIARY);
        assert_eq!(
            gate.disposition(QuitInputSource::Terminal(AUXILIARY)),
            QuitDisposition::QueueForKeyboard
        );
        assert_eq!(
            gate.disposition(QuitInputSource::Frame(AUXILIARY_FRAME)),
            QuitDisposition::QueueForKeyboard
        );

        frames.forget(AUXILIARY_FRAME);
        assert_eq!(
            gate.disposition(QuitInputSource::Frame(AUXILIARY_FRAME)),
            QuitDisposition::Interrupt
        );
    }

    #[test]
    fn relocking_and_unlocking_publish_the_new_owner() {
        let (gate, _frames) = gate_with_frames();
        gate.publish(KeyboardQuitOwner::Keyboard(PRIMARY));
        gate.publish(KeyboardQuitOwner::Keyboard(AUXILIARY));
        assert_eq!(
            gate.disposition(QuitInputSource::Frame(PRIMARY_FRAME)),
            QuitDisposition::QueueForKeyboard
        );
        assert_eq!(
            gate.disposition(QuitInputSource::Terminal(AUXILIARY)),
            QuitDisposition::Interrupt
        );
        gate.publish(KeyboardQuitOwner::AnyKeyboard);
        for source in all_sources() {
            assert_eq!(gate.disposition(source), QuitDisposition::Interrupt);
        }
    }

    #[test]
    fn a_replaced_frame_table_is_read_instead() {
        let (gate, _old) = gate_with_frames();
        gate.publish(KeyboardQuitOwner::Keyboard(PRIMARY));
        let replacement = FrameTerminals::default();
        replacement.assign(AUXILIARY_FRAME, PRIMARY);
        gate.share_frame_terminals(&replacement);
        assert_eq!(
            gate.disposition(QuitInputSource::Frame(AUXILIARY_FRAME)),
            QuitDisposition::Interrupt
        );
    }
}
