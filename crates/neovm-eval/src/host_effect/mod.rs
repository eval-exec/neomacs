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
pub(crate) mod native_pending;

pub(crate) mod owner_step;
