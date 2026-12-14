//! `DispatchedResizeRequest` is minted only inside the window-size hook
//! branch (`request_live_gui_frame_resize_and_keep_pending`). Its field and
//! constructor are private to the frame module, so an external crate cannot
//! forge the token that authorizes `wait_for_live_gui_resize_after_request`.
use neovm_display::emacs_core::frame::{DispatchedResizeRequest, HookDispatch};
use neovm_value::display_vocab::GuiResizeRequestId;

fn main() {
    let forged = DispatchedResizeRequest {
        request_id: GuiResizeRequestId::FIRST,
    };
    let _ = HookDispatch::Dispatched(forged);
}
