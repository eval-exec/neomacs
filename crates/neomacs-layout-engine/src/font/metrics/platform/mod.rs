//! Platform Abstraction Layer for native opened-font face caches,
//! device-metric probes, and host-specific advance policies.

std::cfg_select! {
    target_os = "linux" => {
        mod linux;
        pub(super) use linux::*;
    }
    target_os = "macos" => {
        mod macos;
        pub(super) use macos::*;
    }
    windows => {
        mod windows;
        pub(super) use windows::*;
    }
    _ => {
        mod unsupported;
        pub(super) use unsupported::*;
    }
}

#[cfg(any(target_os = "macos", windows))]
pub(self) const ASCII_PRINTABLE: [u32; 95] = {
    let mut codes = [0u32; 95];
    let mut i = 0usize;
    while i < 95 {
        codes[i] = 32 + i as u32;
        i += 1;
    }
    codes
};

#[cfg(any(target_os = "macos", windows))]
pub(self) fn ascii_advances_from_glyph_metrics(
    measured: Vec<Option<neomacs_font_materializer::GlyphTextMetrics>>,
    materialized: &super::LayoutFontHandle,
    fallback_space_width: f32,
) -> [f32; 128] {
    let space_width = measured
        .first()
        .and_then(|entry| entry.as_ref())
        .map(|glyph| glyph.extents.advance_px)
        .filter(|width| super::valid_advance(*width))
        .or_else(|| {
            materialized
                .px_metrics
                .map(|metrics| metrics.metrics().space_width as f32)
                .filter(|width| super::valid_advance(*width))
        })
        .unwrap_or(fallback_space_width);
    let mut widths = [space_width; 128];
    for (offset, entry) in measured.into_iter().enumerate() {
        let byte = 32 + offset;
        if let Some(glyph) = entry
            && super::valid_advance(glyph.extents.advance_px)
        {
            widths[byte] = glyph.extents.advance_px;
        }
    }
    widths
}
