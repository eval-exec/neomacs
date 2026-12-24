#[derive(Clone, Copy, Debug)]
pub(crate) struct PlatformSignalWake;

impl PlatformSignalWake {
    #[inline]
    pub(in super::super) const fn none() -> Self {
        Self
    }

    #[inline]
    pub(in super::super) fn register(_poller: Option<&polling::Poller>) -> Self {
        Self
    }

    #[inline]
    pub(in super::super) fn is_installed(&self) -> bool {
        false
    }

    #[cfg(test)]
    #[inline]
    pub(in super::super) fn clear(&mut self) {}

    #[inline]
    pub(crate) fn drain_if_installed(&self) {}

    #[inline]
    pub(in super::super) fn handle_poll_event(&self, _event_key: usize) -> bool {
        false
    }
}
