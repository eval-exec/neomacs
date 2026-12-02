//! Bounded native GUI maintenance between completed commands.
//!
//! Logical redisplay (Lisp hooks, fontification, mode-line `:eval`, layout)
//! is governed solely by GNU's `input_was_pending` gate in `read_char`
//! (`src/keyboard.c:2694-2721`, `:3424`) for both GUI and `-nw`. This hook
//! may run only bounded, Lisp-free, layout-free native auxiliary coverage
//! publication (`display_idle_maintenance_fn`, `&Context`, <= 1 ms budget).
use super::*;
#[cfg(feature = "test-support")]
use crate::emacs_core::eval::{DisplayMaintenanceOutcome, DisplayMaintenancePublication};
#[cfg(feature = "test-support")]
use std::{cell::Cell, rc::Rc};

impl crate::emacs_core::Context {
    #[doc(hidden)]
    pub fn service_gui_command_boundary(&mut self) -> Result<(), neovm_value::error::Flow> {
        self.service_gui_command_boundary_at(Instant::now())
    }

    #[doc(hidden)]
    pub fn service_gui_command_boundary_at(
        &mut self,
        now: Instant,
    ) -> Result<(), neovm_value::error::Flow> {
        // This callback is installed by the GUI frontend for bounded native
        // auxiliary scroll-coverage maintenance only. It never runs timers,
        // Lisp hooks, or logical redisplay while input is pending.
        let pending = self.command_loop.keyboard.has_pending_low_level_input()
            || self.has_pending_command_input_for_query()
            || self.host_input_queued();
        if self.display_idle_maintenance_fn.is_none() || !pending {
            self.command_loop.gui_display_deadline = None;
            return Ok(());
        }
        let period = Duration::from_nanos(1_000_000_000 / 60);
        let deadline = self
            .command_loop
            .gui_display_deadline
            .get_or_insert(now + period);
        if now < *deadline {
            return Ok(());
        }
        *deadline = now + period;
        let service_started = Instant::now();
        if let Some(mut maintenance) = self.display_idle_maintenance_fn.take() {
            let _outcome = maintenance(self);
            self.display_idle_maintenance_fn = Some(maintenance);
        }
        self.command_loop.gui_display_deadline =
            Some(now + period.max(service_started.elapsed().saturating_mul(2)));
        Ok(())
    }
    // Core supplies its canonical Context factory; private assertions stay with the owner.
    #[cfg(feature = "test-support")]
    pub(crate) fn run_gui_service_keeps_deadline_and_pending_input_order_fixture(
        make_context: fn() -> Self,
    ) {
        // GNU `read_char` (`src/keyboard.c:2694-2721`, `:3424`) owns the sole
        // logical redisplay decision. While input remains queued, the GUI
        // command boundary runs only bounded native maintenance — never timers,
        // `pre-redisplay-function`, or `redisplay_for_input_wait` — even when
        // redisplay debt or a due timer exists.
        let _policy = super::super::RedisplayHookPolicyGuard::legacy();
        let mut eval = make_context();
        eval.eval_str(
            "(setq inhibit-redisplay nil
                   timer-list nil timer-idle-list nil
                   gui-service-pre-count 0 gui-service-timer-count 0
                   pre-redisplay-function
                   (lambda (_windows)
                     (setq gui-service-pre-count (1+ gui-service-pre-count))))
             (fset 'timer-event-handler
                   (lambda (_timer)
                     (setq timer-list nil
                           gui-service-timer-count (1+ gui-service-timer-count))))",
        )
        .unwrap();
        let captures = Rc::new(Cell::new(0));
        let observed = captures.clone();
        eval.display_idle_maintenance_fn = Some(Box::new(move |_| {
            observed.set(observed.get() + 1);
            DisplayMaintenanceOutcome {
                next_wake: None,
                publication: DisplayMaintenancePublication::PublishedNatively,
            }
        }));
        let paints = Rc::new(Cell::new(0));
        let observed = paints.clone();
        eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |_| {
            observed.set(observed.get() + 1)
        }));
        eval.redisplay().expect("accept an ordinary baseline first");
        assert_eq!(paints.get(), 1);
        paints.set(0);
        eval.eval_str("(setq gui-service-pre-count 0)").unwrap();
        assert_eq!(
            eval.auxiliary_redisplay_readiness(eval.redisplay_generation()),
            Ok(())
        );
        for ch in ['a', 'b'] {
            eval.command_loop.unread_key(KeyEvent::char(ch));
        }
        let now = Instant::now();
        eval.service_gui_command_boundary_at(now).unwrap();
        eval.service_gui_command_boundary_at(now + Duration::from_millis(8))
            .unwrap();
        assert_eq!(captures.get(), 0);
        eval.service_gui_command_boundary_at(now + Duration::from_millis(20))
            .unwrap();
        assert_eq!(captures.get(), 1);
        assert_eq!(paints.get(), 0);
        assert_eq!(
            eval.eval_symbol("gui-service-pre-count").unwrap(),
            Value::fixnum(0)
        );
        eval.service_gui_command_boundary_at(now + Duration::from_millis(21))
            .unwrap();
        assert_eq!(captures.get(), 1);
        // Neither a due timer nor redisplay debt may trigger Lisp or logical
        // redisplay from the command boundary while input stays queued; GNU
        // leaves both to `read_char`'s `input_was_pending` gate.
        eval.set_variable(
            "timer-list",
            Value::list(vec![Value::from(super::super::GnuTimerTimestamp::now())]),
        );
        eval.service_gui_command_boundary_at(now + Duration::from_secs(1))
            .unwrap();
        assert_eq!(captures.get(), 2);
        assert_eq!(paints.get(), 0);
        assert_eq!(
            eval.eval_symbol("gui-service-pre-count").unwrap(),
            Value::fixnum(0)
        );
        assert_eq!(
            eval.eval_symbol("gui-service-timer-count").unwrap(),
            Value::fixnum(0)
        );
        eval.invalidate_redisplay();
        eval.service_gui_command_boundary_at(now + Duration::from_secs(2))
            .unwrap();
        assert_eq!(captures.get(), 3);
        assert_eq!(paints.get(), 0);
        assert_eq!(
            eval.eval_symbol("gui-service-pre-count").unwrap(),
            Value::fixnum(0)
        );
        assert_eq!(
            eval.command_loop.read_key_event(),
            Some(Value::fixnum('a' as i64))
        );
        assert_eq!(
            eval.command_loop.read_key_event(),
            Some(Value::fixnum('b' as i64))
        );
        eval.service_gui_command_boundary_at(now + Duration::from_secs(3))
            .unwrap();
        assert_eq!(captures.get(), 3, "idle wait owns idle maintenance");
        assert!(eval.command_loop.gui_display_deadline.is_none());
    }
}

#[cfg(test)]
#[path = "tests/display_service_test.rs"]
mod tests;
