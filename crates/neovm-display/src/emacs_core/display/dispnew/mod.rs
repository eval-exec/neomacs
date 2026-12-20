mod frame_or_buffer_changed;

#[doc(hidden)]
pub use frame_or_buffer_changed::{
    builtin_frame_or_buffer_changed_p, builtin_frame_or_buffer_changed_p_slice,
};

pub mod pure;
