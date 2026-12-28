//! Where a daemon runs the graphical render loop it opens after startup.
//!
//! The winit event loop stays on the thread that creates it. Linux accepts any
//! thread, so the connection gets one of its own. AppKit accepts only the
//! process's first thread, so a macOS daemon runs Lisp on a worker and leaves
//! that thread waiting for the connection.

use super::BoundedWorkerHandle;

/// The thread a late graphical connection's render loop runs on.
pub(super) enum RenderLoopHost {
    /// A new thread for each connection.
    #[cfg_attr(
        target_os = "macos",
        expect(dead_code, reason = "AppKit needs Thread 0")
    )]
    OwnThread,
    /// The process's first thread, waiting in [`main_thread::run_beside`].
    #[cfg(target_os = "macos")]
    MainThread(main_thread::MainThreadJobs),
}

impl RenderLoopHost {
    /// Run `session` with the host its late graphical connections need, and
    /// return its result to the process's first thread.
    pub(super) fn run_session<R: Send + 'static>(
        session: impl FnOnce(Self) -> R + Send + 'static,
    ) -> R {
        std::cfg_select! {
            target_os = "macos" => {
                main_thread::run_beside(move |jobs| session(Self::MainThread(jobs)))
            }
            _ => session(Self::OwnThread),
        }
    }

    /// Start `body`, which creates the event loop and runs it until shutdown.
    pub(super) fn start(
        &self,
        body: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<BoundedWorkerHandle> {
        match self {
            Self::OwnThread => BoundedWorkerHandle::spawn("gui-connection", body),
            #[cfg(target_os = "macos")]
            Self::MainThread(jobs) => {
                let (handle, job) = BoundedWorkerHandle::for_borrowed_thread(body);
                jobs.submit(job)?;
                Ok(handle)
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) mod main_thread {
    use crossbeam_channel::{Receiver, Sender, TryRecvError};
    use neomacs_display_protocol::{MainThreadExecutor, MainThreadTask};
    use neomacs_display_runtime::render_thread::macos_main_thread::{
        dispatch_on_macos_main_runloop, interrupt_macos_main_runloop_wait,
        wait_on_macos_main_runloop, wake_macos_main_runloop,
    };
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

    pub(crate) type Job = Box<dyn FnOnce() + Send>;

    enum Message {
        Run(Job),
        SessionEnded,
    }

    /// Submits work to the process's first thread.
    pub(crate) struct MainThreadJobs {
        sender: Sender<Message>,
    }

    impl MainThreadJobs {
        pub(super) fn submit(&self, job: Job) -> std::io::Result<()> {
            self.sender
                .send(Message::Run(job))
                .map_err(|_| std::io::Error::other("the main thread is not accepting work"))?;
            interrupt_macos_main_runloop_wait();
            Ok(())
        }
    }

    /// Releases the process's first thread when the session returns or
    /// unwinds. A closed channel could not: the evaluator, which owns a
    /// [`MainThreadJobs`], is deliberately leaked at exit.
    struct EndSessionOnDrop(Sender<Message>);

    impl Drop for EndSessionOnDrop {
        fn drop(&mut self) {
            let _ = self.0.send(Message::SessionEnded);
            interrupt_macos_main_runloop_wait();
        }
    }

    /// Run `session` on a worker thread while the calling thread, the process's
    /// first, runs the jobs it submits. Returns when the session has ended.
    pub(crate) fn run_beside<R: Send + 'static>(
        session: impl FnOnce(MainThreadJobs) -> R + Send + 'static,
    ) -> R {
        let (sender, messages) = crossbeam_channel::unbounded();
        let end = EndSessionOnDrop(sender.clone());
        let worker = std::thread::Builder::new()
            .name("neomacs-evaluator".to_owned())
            .stack_size(super::super::GUI_EVALUATOR_THREAD_STACK_SIZE)
            .spawn(move || {
                let _end = end;
                session(MainThreadJobs { sender })
            })
            .expect("failed to spawn the daemon evaluator thread");
        serve(&messages);
        match worker.join() {
            Ok(result) => result,
            Err(payload) => resume_unwind(payload),
        }
    }

    fn serve(messages: &Receiver<Message>) {
        loop {
            match messages.try_recv() {
                // The panic hook reports a panicking render loop. The daemon
                // outlives it, as it does on platforms where the loop has a
                // thread of its own.
                Ok(Message::Run(job)) => drop(catch_unwind(AssertUnwindSafe(job))),
                Err(TryRecvError::Empty) => wait_on_macos_main_runloop(),
                Ok(Message::SessionEnded) | Err(TryRecvError::Disconnected) => return,
            }
        }
    }

    /// Reaches the process's first thread through its run loop, which turns
    /// both while [`run_beside`] waits and while a render loop runs. Dynamic
    /// modules that link AppKit use it before a daemon has a display host.
    pub(crate) struct MainRunLoopExecutor;

    impl MainThreadExecutor for MainRunLoopExecutor {
        fn dispatch(&self, task: MainThreadTask) -> Result<(), String> {
            dispatch_on_macos_main_runloop(task);
            Ok(())
        }

        fn wake_pump(&self) {
            wake_macos_main_runloop();
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
#[path = "tests/render_loop_host_test.rs"]
mod tests;
