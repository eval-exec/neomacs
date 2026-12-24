use super::super::{
    ProcessWaitBackend, ProcessWaitBackendInterest, ProcessWaitEvents, ProcessWaitInterestSource,
};

#[inline]
pub(in super::super) fn try_poll_zero_timeout(
    _backend: &ProcessWaitBackend,
    _poller: &polling::Poller,
    _source: &ProcessWaitInterestSource<'_>,
    _interest: ProcessWaitBackendInterest,
) -> Option<ProcessWaitEvents> {
    None
}
