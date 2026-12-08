//! Option S r2 (lead #21940/#21943): `BufferManagerMut` has no production
//! switch of the current buffer. A Context's host mirrors follow the current
//! buffer, so every switch goes through `Context::select_current_buffer`;
//! a split-borrow helper holding only the view cannot switch at all.
//!
//! Bindings are declared `mut` (`#![allow(unused_mut)]` keeps `.stderr`
//! clean) so the SOLE reason compilation fails is the missing method.
#![allow(unused_mut)]

use neovm_core::emacs_core::eval::Context;

fn switch_through_the_view(ctx: &mut Context) {
    let mut bm = ctx.buffer_manager_view_mut();
    let id = bm.create_buffer("view-switch");
    bm.switch_current(id);
    bm.switch_current_unrecorded(id);
    bm.set_current(id);
    let _ = bm.switch_current_as(id, neovm_core::buffer::BufferRecording::Recorded);
}

fn main() {}
