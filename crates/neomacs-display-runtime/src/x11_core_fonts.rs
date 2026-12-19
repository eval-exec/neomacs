//! The X server's core-font families for GNU's `x` font driver.
//!
//! GNU's `xfont_list_family` (`src/xfont.c:593-649`) lists
//! `XListFonts (display, "-*-*-*-*-*-*-*-*-*-*-*-*-*-*", 0x8000)` and keeps
//! each name's family field.  An X error yields no fonts.  The family parsing
//! lives with the frame composition in
//! `neomacs_layout_engine::font_backend::linux_family_list`.

use neomacs_layout_engine::font_backend::linux_family_list::{self, XCoreFamilyBytes};
use x11rb::protocol::xproto::ConnectionExt as _;

const ALL_FONTS_PATTERN: &[u8] = b"-*-*-*-*-*-*-*-*-*-*-*-*-*-*";
const MAX_NAMES: u16 = 0x8000;

/// The core-font families of the X display named DISPLAY, in server order.
pub fn x11_core_font_families(display: &str) -> Vec<XCoreFamilyBytes> {
    let Ok((connection, _screen)) = x11rb::connect(Some(display)) else {
        return Vec::new();
    };
    let Ok(cookie) = connection.list_fonts(MAX_NAMES, ALL_FONTS_PATTERN) else {
        return Vec::new();
    };
    let Ok(reply) = cookie.reply() else {
        return Vec::new();
    };
    linux_family_list::x_core_families_from_names(
        reply.names.iter().map(|name| name.name.as_slice()),
    )
}
