use std::io;

use neovm_value::heap_types::ProcessId;

pub(super) type PlatformWithholdKey = ();

#[derive(Debug, Default)]
pub(super) struct PlatformWithhold;

impl PlatformWithhold {
    #[inline]
    pub(super) fn register_key(
        &self,
        _pid: ProcessId,
        _key: PlatformWithholdKey,
        _desired_event: polling::Event,
        _mode: polling::PollMode,
    ) {
    }

    #[inline]
    pub(super) fn update_key_on_modify(
        &self,
        _pid: ProcessId,
        _key: PlatformWithholdKey,
        _poller: &polling::Poller,
        _desired_event: polling::Event,
        _mode: polling::PollMode,
    ) -> Option<io::Result<()>> {
        None
    }

    #[inline]
    pub(super) fn unregister_key(&self, _pid: ProcessId, _key: PlatformWithholdKey) {}

    #[inline]
    pub(super) fn remove_process(&self, _pid: ProcessId) {}

    #[inline]
    pub(super) fn withhold_processes(&self, _poller: &polling::Poller, _pids: &[(ProcessId, u64)]) {
    }

    #[inline]
    pub(super) fn rearm_processes(&self, _poller: &polling::Poller, _pids: &[(ProcessId, u64)]) {}
}
