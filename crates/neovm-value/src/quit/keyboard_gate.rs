//! GNU's store-time quit check for input producers.
//!
//! GNU decides what a typed quit character does when the event is stored
//! (`kbd_buffer_store_buffered_event`, `src/keyboard.c:3790-3812`): while
//! input is locked to one keyboard (`single_kboard`), a quit character typed
//! on another keyboard does not interrupt the running command; it replaces
//! that keyboard's queued input and is read once the lock is released.
//! Neomacs stores events on its input threads, which cannot see the
//! evaluator's keyboard state, so the evaluator publishes the part of it
//! that decides this, and each producer asks before raising a quit.

use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Where a typed quit character came from, as its producer knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitInputSource {
    /// A text terminal's own input, by terminal id.
    Terminal(u64),
    /// A frame, by frame id; GNU's `event->frame_or_window`.
    Frame(u64),
}

/// Whose quit character interrupts the running command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum KeyboardQuitOwner {
    /// GNU's any-kboard state: every keyboard's.
    #[default]
    AnyKeyboard,
    /// GNU's single-kboard state: only the keyboard of `terminal`.
    /// `frames` maps every frame that existed when the lock was published
    /// to its terminal (GNU `FRAME_KBOARD`).
    Keyboard {
        terminal: u64,
        frames: HashMap<u64, u64>,
    },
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

impl KeyboardQuitOwner {
    fn disposition(&self, source: QuitInputSource) -> QuitDisposition {
        let Self::Keyboard { terminal, frames } = self else {
            return QuitDisposition::Interrupt;
        };
        let source_terminal = match source {
            QuitInputSource::Terminal(source_terminal) => Some(source_terminal),
            QuitInputSource::Frame(frame) => frames.get(&frame).copied(),
        };
        match source_terminal {
            // A frame made after the lock was published, or the selected
            // frame named by id zero, has no entry; interrupting keeps C-g
            // able to stop the command, as it could before the lock.
            None => QuitDisposition::Interrupt,
            Some(source_terminal) if source_terminal == *terminal => QuitDisposition::Interrupt,
            Some(_) => QuitDisposition::QueueForKeyboard,
        }
    }
}

/// The published owner.  `locked` lets the any-kboard state, which is the
/// state of every single-terminal session, answer with one load.
#[derive(Debug, Default)]
pub(super) struct KeyboardQuitGate {
    locked: AtomicBool,
    owner: RwLock<KeyboardQuitOwner>,
}

impl KeyboardQuitGate {
    pub(super) fn disposition(&self, source: QuitInputSource) -> QuitDisposition {
        if !self.locked.load(Ordering::Acquire) {
            return QuitDisposition::Interrupt;
        }
        self.owner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .disposition(source)
    }

    /// Readers consult `owner` only after seeing `locked`, so a lock is
    /// written before the flag is raised, and an unlock lowers the flag
    /// first.  Publishing the any-kboard state while unlocked, which every
    /// command in a single-terminal session does, is one atomic swap.
    pub(super) fn publish(&self, owner: KeyboardQuitOwner) {
        match owner {
            KeyboardQuitOwner::AnyKeyboard => {
                if self.locked.swap(false, Ordering::AcqRel) {
                    *self.write_owner() = KeyboardQuitOwner::AnyKeyboard;
                }
            }
            owner @ KeyboardQuitOwner::Keyboard { .. } => {
                *self.write_owner() = owner;
                self.locked.store(true, Ordering::Release);
            }
        }
    }

    fn write_owner(&self) -> std::sync::RwLockWriteGuard<'_, KeyboardQuitOwner> {
        self.owner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locked_to(terminal: u64) -> KeyboardQuitGate {
        let gate = KeyboardQuitGate::default();
        gate.publish(KeyboardQuitOwner::Keyboard {
            terminal,
            frames: HashMap::from([(10, 0), (20, 7)]),
        });
        gate
    }

    #[test]
    fn any_keyboard_lets_every_quit_interrupt() {
        let gate = KeyboardQuitGate::default();
        for source in [QuitInputSource::Terminal(7), QuitInputSource::Frame(20)] {
            assert_eq!(gate.disposition(source), QuitDisposition::Interrupt);
        }
    }

    #[test]
    fn a_locked_out_keyboards_quit_is_queued() {
        let gate = locked_to(0);
        assert_eq!(
            gate.disposition(QuitInputSource::Terminal(0)),
            QuitDisposition::Interrupt
        );
        assert_eq!(
            gate.disposition(QuitInputSource::Frame(10)),
            QuitDisposition::Interrupt
        );
        assert_eq!(
            gate.disposition(QuitInputSource::Terminal(7)),
            QuitDisposition::QueueForKeyboard
        );
        assert_eq!(
            gate.disposition(QuitInputSource::Frame(20)),
            QuitDisposition::QueueForKeyboard
        );
        assert_eq!(
            gate.disposition(QuitInputSource::Frame(30)),
            QuitDisposition::Interrupt,
            "a frame the lock did not know interrupts"
        );
    }

    #[test]
    fn unlocking_restores_interrupts() {
        let gate = locked_to(0);
        gate.publish(KeyboardQuitOwner::AnyKeyboard);
        assert_eq!(
            gate.disposition(QuitInputSource::Terminal(7)),
            QuitDisposition::Interrupt
        );
        gate.publish(KeyboardQuitOwner::AnyKeyboard);
        assert_eq!(
            gate.disposition(QuitInputSource::Frame(20)),
            QuitDisposition::Interrupt
        );
    }

    #[test]
    fn relocking_publishes_the_new_owner() {
        let gate = locked_to(0);
        gate.publish(KeyboardQuitOwner::AnyKeyboard);
        gate.publish(KeyboardQuitOwner::Keyboard {
            terminal: 7,
            frames: HashMap::from([(10, 0), (20, 7)]),
        });
        assert_eq!(
            gate.disposition(QuitInputSource::Frame(10)),
            QuitDisposition::QueueForKeyboard
        );
        assert_eq!(
            gate.disposition(QuitInputSource::Terminal(7)),
            QuitDisposition::Interrupt
        );
    }
}
