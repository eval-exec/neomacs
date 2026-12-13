//! Dormant contracts for owner-selected native host effects.
//!
//! Primitive dispatch stays unchanged. Native effects terminate in existing
//! projection owners; hosted activation and routed implementations are later
//! stages. No owner provenance or host service can be constructed here.

pub mod contracts;

#[doc(hidden)]
pub mod selection;

#[doc(hidden)]
pub mod display_event;

#[doc(hidden)]
pub mod frame_host;

#[doc(hidden)]
pub mod font_host;

#[doc(hidden)]
pub mod platform_host;

#[doc(hidden)]
pub mod image_host;

#[doc(hidden)]
pub mod popup_host;

#[doc(hidden)]
pub mod xwidget_host;

#[doc(hidden)]
pub mod encoded;

#[doc(hidden)]
pub mod wake;

pub(crate) mod native_outcome;
#[allow(dead_code)]
// Dormant host-effect contract module; exercised by host_effect_ui trybuild and host-service-transport.
pub(crate) mod native_pending;

#[allow(dead_code)]
// Dormant host-effect contract module; exercised by host_effect_ui trybuild (line-number sensitive).
pub(crate) mod owner_step;
