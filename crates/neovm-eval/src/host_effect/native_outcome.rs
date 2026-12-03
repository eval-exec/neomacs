//! Owned native outcomes shared by serial Green host service and released
//! native adapters. Registered Lisp values and errors remain in their owner.

use crate::host_effect::contracts::OwnedNativeData;

/// Why the requesting owner no longer wants ordinary native completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CancelReason {
    TargetSignal,
    TargetQuit,
    OwnerEnded,
    SessionClosing,
}

impl CancelReason {
    /// Whether an uncancellable request (`OwnedNativeData::defers_cancellation`)
    /// holds this cancellation until after the native / main-Context work
    /// completes rather than suppressing it before dispatch.
    ///
    /// Matched exhaustively so any future `CancelReason` variant forces an
    /// explicit classification instead of silently suppressing uncancellable
    /// native releases.
    pub(crate) const fn is_deferred_by_uncancellable_request(self) -> bool {
        match self {
            Self::TargetQuit | Self::TargetSignal => true,
            Self::OwnerEnded | Self::SessionClosing => false,
        }
    }
}

/// Native-only payloads. Registered Lisp errors remain in the root registry.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NativeReply {
    Returned(OwnedNativeData),
    LispError(OwnedNativeData),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NativeOutcome {
    Reply(NativeReply),
    Interrupted(CancelReason),
    HostClosed,
}
