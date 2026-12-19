# Frame font drivers

Status: design; step 0 is implemented.

## Why

GNU Emacs keeps a font driver list per frame (`f->font_driver_list`). Its
`font-backend` frame parameter turns drivers on and off and reorders them
(`gui_set_font_backend`, `src/frame.c:5742-5795`, and `font_update_drivers`,
`src/font.c:3622-3729`).

Every font query a frame makes goes through that list:

- `font_list_entities` (`src/font.c:2801`) and `font_matching_entity`
  (`src/font.c:2885`) ask only the drivers that are on. Through them, so do
  `list-fonts`, `font-list`, `find-font`, `x-list-fonts`, fontset and face
  realization, and `font-at`'s fallback.
- `font-family-list` (`src/font.c:4442-4462`) asks every driver, on or off, in
  list order.
- When the drivers change on a frame with a font, `gui_set_font_backend` frees
  the realized faces and calls the port's `default_font_parameter`
  (`src/frame.c:5772-5794`), so the default font is chosen again from the new
  drivers.

Neomacs has the list but not the routing. Until every query goes through it,
`font-backend` is observable (`frame-parameter` and `font-family-list` match
GNU) but does not change which fonts a frame uses.

## What exists (step 0, merged in #1112)

- `neovm_value::font_driver`:
  - `FontDriverKind`, the driver type symbols: ftcr, ftcrhb, x, mac-ct,
    harfbuzz, uniscribe and gdi.
  - `FontDriverPort`, each port's registration order.
  - `FontDriverRequest`.
  - `FrameFontDrivers`: `update` is `font_update_drivers`, and `update_dotted`
    is GNU's partial walk over a dotted list.
- `Frame::font_drivers`, installed at creation by `FontBackendPlan`. The plan
  is resolved before the frame exists and committed infallibly afterwards.
- The `font-backend` handler `set_frame_font_backend`.
- `font-family-list`:
  - The display host receives the frame's list order.
  - `compose_frame_family_list` maps each driver to a `FamilyEnumeration`:
    Fontconfig, XCore, CoreText, or the two GDI enumerations.

## The blocker: every advertised driver must be real

Routing queries through the on drivers is only correct when each driver can do
what GNU's does: list, match, open, measure and draw.

Neomacs's renderer opens fonts through one native catalog per platform:
Fontconfig/FreeType on Linux, CoreText on macOS, DirectWrite and GDI on
Windows. That catalog stands in for these GNU drivers:

| Port | GNU drivers | Neomacs today |
|---|---|---|
| X11 (Cairo) | ftcr, ftcrhb, **x** | Fontconfig stands in for ftcr and ftcrhb; **no core-font driver** |
| pgtk (Wayland) | ftcr, ftcrhb | Fontconfig |
| NS | mac-ct | CoreText |
| w32 | harfbuzz, uniscribe, gdi | one Windows catalog for all three |

So `x` is listed (families only, through x11rb `ListFonts`) but cannot be
opened. If queries were gated on the on drivers today, a frame with
`font-backend` `(x)` would have no fonts. That is worse than the current
behaviour, so the gating waits for step 1.

## Step 1: the X core font driver

A `CoreFontDriver` in the display runtime implements GNU's `xfont_driver`
(`src/xfont.c:1131-1146`) over x11rb:

- **`list` and `match`:** `ListFontsWithInfo` with XLFD patterns built from the
  spec, as `xfont_list_pattern` does. That includes its registry and script
  handling (`xfont_scripts_cache`) and the scalable-font rules.
- **`list_family`:** already exists (`x11_core_fonts`).
- **`open`:**
  - `OpenFont` plus `QueryFont`: per-char metrics, min/max bounds, ascent and
    descent, and the `FONT`, `AVERAGE_WIDTH`, `PIXEL_SIZE` and
    `RELATIVE_WEIGHT` properties.
  - The entity becomes a font object with GNU's field values (`xfont_open`).
- **`encode_char`:** as `xfont_encode_char` does it (`src/xfont.c`):
  - Map the character through the font's encoding charset, which comes from
    its XLFD registry. For example, ISO-8859-5 maps U+0410 to `0xb0`.
    `CHARSET_INVALID_CODE` becomes `FONT_INVALID_CODE`.
  - If the font has a repertory charset, the character must also encode in
    it.
  - Otherwise the code must have per-char metrics (`xfont_get_pcm` over the
    `QueryFont` char infos: byte1 and byte2 ranges, `default_char`).
- **`has_char` and `text_extents`:** from the same encoding and the
  `QueryFont` char infos, as `xfont_has_char` and `xfont_text_extents` do.
- **`draw`:**
  - X core glyphs exist only on the server, and the X server's font path may
    hold fonts the client cannot read. So glyphs are rasterized on the server:
    draw each needed glyph with `ImageText16` into a depth-1 pixmap, read it
    back with `GetImage`, and cache it in the glyph atlas the wgpu renderer
    already uses.
  - FreeType can read PCF and BDF files, but only for fonts on the client's
    own disk. It would be wrong for a remote display, so it is not the design.

The driver owns its X connection through the existing display identity. It
exists only on X11 frames: GNU's pgtk build has no `x` driver, and
`FontDriverPort::Pgtk` already omits it.

Typed shape:

```rust
/// The family a font entity came from; GNU's entity `:type`.
pub enum FontBackendEntity {
    Native(NativeFontEntity),   // ftcr/ftcrhb/mac-ct/harfbuzz/uniscribe/gdi
    XCore(CoreFontEntity),      // x
}

/// A display host's font services, one per driver kind it can serve.
pub trait FrameFontDriver {
    fn kind(&self) -> FontDriverKind;
    fn list(&mut self, spec: &FontSpec) -> Vec<FontBackendEntity>;
    fn open(&mut self, entity: &FontBackendEntity, pixel_size: PixelSize)
        -> Result<OpenedFont, FontOpenError>;
    // has_char, encode_char, text_extents, draw: on OpenedFont
}
```

On Windows, the same shape splits the one catalog into the harfbuzz,
uniscribe and gdi drivers. Their listing rules already differ (#1068), and the
entity's `:type` must carry the driver that produced it.

## Step 2: every query asks the on drivers

- The font host request carries the frame's on drivers, as `ListFontFamilies`
  already carries the list order. That applies to `ListFonts`, `MatchFont`,
  `OpenFont` and fontset/face realization.
- The host composes results per driver, in list order, the way
  `font_list_entities` concatenates the on drivers' lists. Each entity keeps
  its driver kind.
- The `FontDriverKind` → driver mapping is exhaustive, so adding a driver
  forces every query path to decide.

## Step 3: changing drivers re-chooses the default font

After `FrameFontDrivers::update` on a frame that has a font:

- Free the realized faces.
- Run the port's `default_font_parameter` equivalent. That is the existing
  default-font resolution, now restricted to the on drivers.
- Set the face-change flag, as `gui_set_font_backend` does.

## Evidence plan

Each step lands with GUI oracle rows against the attested linux-gtk3 build,
in the style of `font_backend_parameter_gui_oracle`:

- **Step 1:** the driver is tested directly, because Lisp cannot reach it
  until step 2 routes queries through the on drivers:
  - listing `fixed` on Xvfb;
  - opening it, and checking the opened font's metrics and properties
    against `xfontsel`/`xlsfonts` output for the same server;
  - `encode_char` for ASCII and for a Cyrillic character on an ISO-8859-5
    font.
- **Step 2:** GUI oracle rows with `font-backend` `(x)`:
  - `(list-fonts (font-spec :family "fixed"))`;
  - `font-xlfd-name`, `query-font` and `font-get :type`;
  - after `(set-frame-font "fixed")`, `(font-at (point-min))` in a buffer with
    text.

  Plus `list-fonts` and `find-font` under each `font-backend` value in the
  existing fixture.
- **Step 3:** `(frame-parameter nil 'font)` after `font-backend` changes away
  from the default font's driver.

Windows rows run on the pinned windows-w32 oracle on winwin.

## Not in scope

- **Exact GTK chrome geometry.** GNU's GTK menu-bar height comes from the GTK
  theme (font, padding, DPI), varies between GNU installations, and is not a
  contract packages depend on.
  - The contract Neomacs keeps is internal consistency: `frame-geometry`'s
    `menu-bar-size`, the WM base size and the resize requests all use the bar
    Neomacs draws.
  - `Frame::non_text_width` and `Frame::non_text_height` own the non-text size
    (#1115).
