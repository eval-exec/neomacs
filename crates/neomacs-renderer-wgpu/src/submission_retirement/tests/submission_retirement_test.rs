use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use super::{RetirementFence, SubmissionRetirementQueue};

struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn retained_frame_is_released_only_after_its_submission_retires() {
    let (wait_started_tx, wait_started_rx) = mpsc::channel();
    let (complete_tx, complete_rx) = mpsc::channel();
    let releases = Arc::new(AtomicUsize::new(0));
    let retirement = SubmissionRetirementQueue::with_waiter(move |submission| {
        wait_started_tx.send(submission).unwrap();
        complete_rx.recv().unwrap();
    });

    retirement.retire_after(41_u64, DropCounter(releases.clone()));
    assert_eq!(wait_started_rx.recv().unwrap(), 41);
    assert_eq!(releases.load(Ordering::SeqCst), 0);

    complete_tx.send(()).unwrap();
    drop(retirement);
    assert_eq!(releases.load(Ordering::SeqCst), 1);
}

#[test]
fn empty_submit_fence_retires_independently_on_worker() {
    let (wait_started_tx, wait_started_rx) = mpsc::channel();
    let (complete_tx, complete_rx) = mpsc::channel();
    let releases = Arc::new(AtomicUsize::new(0));
    let retirement = SubmissionRetirementQueue::with_waiter(move |fence: RetirementFence<u64>| {
        wait_started_tx.send(fence.into_submission_index()).unwrap();
        complete_rx.recv().unwrap();
    });

    retirement.retire_after(
        RetirementFence::from_submission(Some(7_u64)),
        DropCounter(releases.clone()),
    );
    retirement.retire_after(
        RetirementFence::from_submission(None),
        DropCounter(releases.clone()),
    );

    assert_eq!(wait_started_rx.recv().unwrap(), Some(7));
    assert_eq!(releases.load(Ordering::SeqCst), 0);
    complete_tx.send(()).unwrap();

    assert_eq!(wait_started_rx.recv().unwrap(), None);
    assert_eq!(releases.load(Ordering::SeqCst), 1);
    complete_tx.send(()).unwrap();

    drop(retirement);
    assert_eq!(releases.load(Ordering::SeqCst), 2);
}
