//! Stable `emacs_core` module roots moved from the core crate.

#[path = "editing/bookmark/mod.rs"]
pub mod bookmark;
#[path = "editing/buffer/mod.rs"]
pub mod buffer;
#[path = "editing/buffer_vars/mod.rs"]
pub mod buffer_vars;
#[path = "editing/case_encoding/mod.rs"]
pub mod case_encoding;
#[path = "editing/display_metrics.rs"]
pub mod display_metrics;
#[path = "editing/host/mod.rs"]
pub mod edit_host;
#[path = "editing/editfns/mod.rs"]
pub mod editfns;
#[path = "editing/file_name.rs"]
pub mod file_name;
#[path = "editing/indent/mod.rs"]
pub mod indent;
#[path = "editing/marker/mod.rs"]
pub mod marker;
#[path = "editing/mode/mod.rs"]
pub mod mode;
#[path = "editing/navigation/mod.rs"]
pub mod navigation;
#[path = "editing/position/mod.rs"]
pub mod position;
#[path = "editing/rect/mod.rs"]
pub mod rect;
#[path = "editing/storage_insert.rs"]
mod storage_insert;
#[path = "editing/textprop/mod.rs"]
pub mod textprop;
#[path = "editing/undo/mod.rs"]
pub mod undo;
#[path = "editing/word_wrap.rs"]
pub mod word_wrap;
