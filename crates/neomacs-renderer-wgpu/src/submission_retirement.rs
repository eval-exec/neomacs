use std::sync::mpsc;
use std::thread::{self, JoinHandle};

/// Type-erased ownership retained until one queue submission has completed.
///
/// This is deliberately an ownership-only trait: the retirement thread never
/// inspects a browser frame or imported texture. Dropping the value is the
/// acknowledgement that the exact GPU submission which consumed it retired.
pub(crate) trait RetainedSubmission: Send {}

impl<T: Send> RetainedSubmission for T {}

enum RetirementCommand<S> {
    Retire {
        submission: S,
        retained: Box<dyn RetainedSubmission>,
    },
    Shutdown,
}

/// Serial submission fence which retires foreign resources off the render
/// thread.
///
/// A single FIFO worker matches wgpu queue ordering and avoids one thread per
/// frame. `S` is generic so the ordering/lifetime contract can be tested
/// without constructing a GPU device.
pub(crate) struct SubmissionRetirementQueue<S> {
    sender: mpsc::Sender<RetirementCommand<S>>,
    worker: Option<JoinHandle<()>>,
}

impl<S: Send + 'static> SubmissionRetirementQueue<S> {
    fn with_waiter(mut wait: impl FnMut(S) + Send + 'static) -> Self {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("neomacs-gpu-retirement".to_owned())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    match command {
                        RetirementCommand::Retire {
                            submission,
                            retained,
                        } => {
                            wait(submission);
                            drop(retained);
                        }
                        RetirementCommand::Shutdown => break,
                    }
                }
            })
            .expect("spawn GPU submission retirement worker");
        Self {
            sender,
            worker: Some(worker),
        }
    }

    /// Transfer ownership of resources used by `submission` to the retirement
    /// worker. The resources cannot be observed or released by safe code before
    /// the supplied waiter reports that submission complete.
    pub(crate) fn retire_after<R: Send + 'static>(&self, submission: S, retained: R) {
        // A disconnected worker means the renderer is already shutting down.
        // The failed command owns `retained`, so dropping the send error still
        // releases it exactly once.
        let _ = self.sender.send(RetirementCommand::Retire {
            submission,
            retained: Box::new(retained),
        });
    }
}

/// Queue fence to wait on before releasing retired GPU resources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RetirementFence<S = wgpu::SubmissionIndex> {
    /// Wait until this specific queue submission completes.
    Submission(S),
    /// Wait until the most recent submission at poll time completes.
    ///
    /// Used when `Queue::submit` with an empty iterator returns `None`
    /// (nothing new was submitted, so there is no new `SubmissionIndex`,
    /// yet earlier GPU work may still be in flight). Polling the device
    /// with `submission_index: None` lets the retirement worker make
    /// independent progress without waiting for a later `submit` or `poll`.
    LatestSubmitted,
}

impl<S> RetirementFence<S> {
    pub(crate) fn from_submission(submission: Option<S>) -> Self {
        match submission {
            Some(index) => Self::Submission(index),
            None => Self::LatestSubmitted,
        }
    }

    pub(crate) fn into_submission_index(self) -> Option<S> {
        match self {
            Self::Submission(index) => Some(index),
            Self::LatestSubmitted => None,
        }
    }
}

impl SubmissionRetirementQueue<RetirementFence<wgpu::SubmissionIndex>> {
    pub(crate) fn for_device(device: wgpu::Device) -> Self {
        Self::with_waiter(move |fence| {
            if let Err(error) = device.poll(wgpu::PollType::Wait {
                submission_index: fence.into_submission_index(),
                timeout: None,
            }) {
                tracing::warn!(?error, "failed while retiring a WebView GPU submission");
            }
        })
    }
}

impl<S> Drop for SubmissionRetirementQueue<S> {
    fn drop(&mut self) {
        let _ = self.sender.send(RetirementCommand::Shutdown);
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!("GPU submission retirement worker panicked");
        }
    }
}

#[cfg(test)]
#[path = "submission_retirement/tests/submission_retirement_test.rs"]
mod tests;
