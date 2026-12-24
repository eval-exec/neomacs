//! One exact sized face's ASCII measurements, shared by every font service in
//! the process.
//!
//! GNU opens a font once per display and keeps what `ftcrfont_open` measured
//! (the ASCII printables' hinted advances and the size's extents) on the
//! opened font. Neomacs runs several font services (bootstrap, layout,
//! redisplay shaping, `font-at`, row workers), and two probes in each
//! (pixel metrics and device advances) load the same glyphs. Those loads are
//! a pure function of the face file, the face selector, the weight replay,
//! the pixel size and the load flags, so one record per such key answers all
//! of them. A record is reused only while the file keeps its identity, the
//! same rule [`super::super::super::OtfCapabilityCache`] applies.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use freetype::face::LoadFlag;
use freetype::ffi::FT_Pos;

use super::super::super::file_identity::FileIdentity;
use super::super::request::DeviceFontWeight;

/// The ASCII printables, `' '..='~'`.
pub(super) const PRINTABLE: std::ops::Range<u8> = 32..127;
const PRINTABLE_COUNT: usize = PRINTABLE.end as usize - PRINTABLE.start as usize;

/// How the face's `wght` axis is set before sizing. A best-effort replay
/// falls back to the default instance where an explicit one fails, so the
/// two are different faces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum WeightReplay {
    Default,
    BestEffort(u32),
    Explicit(u32),
}

impl From<DeviceFontWeight> for WeightReplay {
    fn from(weight: DeviceFontWeight) -> Self {
        match weight {
            DeviceFontWeight::Default => Self::Default,
            DeviceFontWeight::LegacyBestEffort(weight) => Self::BestEffort(weight.to_bits()),
            DeviceFontWeight::Explicit(weight) => Self::Explicit(weight.to_bits()),
        }
    }
}

/// Everything a [`SizedAsciiRecord`] depends on besides the file's bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct SizedFaceKey {
    file: String,
    selector: u32,
    weight: WeightReplay,
    pixel_size: u32,
    /// `LoadFlag` has no `Hash`; its bits are the flags.
    load_flags: i32,
}

impl SizedFaceKey {
    pub(super) fn new(
        file: &str,
        selector: u32,
        weight: WeightReplay,
        pixel_size: u32,
        load_flags: LoadFlag,
    ) -> Self {
        Self {
            file: file.to_owned(),
            selector,
            weight,
            pixel_size,
            load_flags: load_flags.bits(),
        }
    }
}

/// What loading the ASCII printables at one size reported, before either
/// probe's rounding and fallback rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SizedAsciiRecord {
    /// Each printable's hinted 26.6 advance, loading the glyph its cmap names
    /// (glyph 0 when it names none); `None` when that load failed.
    printable: [Option<FT_Pos>; PRINTABLE_COUNT],
    /// `FT_Load_Char`'s advance for each printable, where it differs from
    /// [`Self::printable`]: with no selected charmap, FreeType's `FT_Load_Char`
    /// (`src/base/ftobjs.c`) loads the character code as a glyph index, while
    /// `FT_Get_Char_Index` reports none. `None` for a face with a charmap.
    char_codes_as_glyphs: Option<[Option<FT_Pos>; PRINTABLE_COUNT]>,
    /// Glyph 0's hinted 26.6 advance, the fallback for a failed load.
    notdef: Option<FT_Pos>,
    /// The size's 26.6 ascender and descender; `None` when FreeType reports
    /// no size metrics.
    extents: Option<(FT_Pos, FT_Pos)>,
}

impl SizedAsciiRecord {
    /// Load the printables and glyph 0 from FACE, already sized.
    pub(super) fn measure(face: &freetype::Face, flags: LoadFlag) -> Self {
        let advance = |glyph: u32| {
            face.load_glyph(glyph, flags)
                .ok()
                .map(|()| face.glyph().advance().x)
        };
        let mut printable = [None; PRINTABLE_COUNT];
        for (slot, byte) in printable.iter_mut().zip(PRINTABLE) {
            *slot = advance(face.get_char_index(usize::from(byte)).unwrap_or(0));
        }
        let char_codes_as_glyphs = face.raw().charmap.is_null().then(|| {
            let mut loaded = [None; PRINTABLE_COUNT];
            for (slot, byte) in loaded.iter_mut().zip(PRINTABLE) {
                *slot = advance(u32::from(byte));
            }
            loaded
        });
        Self {
            printable,
            char_codes_as_glyphs,
            notdef: advance(0),
            extents: face
                .size_metrics()
                .map(|metrics| (metrics.ascender, metrics.descender)),
        }
    }

    /// The advance of the glyph BYTE's cmap entry names (glyph 0 when none),
    /// or `None` when its load failed.
    pub(super) fn printable(&self, byte: u8) -> Option<FT_Pos> {
        let index = usize::from(byte.checked_sub(PRINTABLE.start)?);
        self.printable.get(index).copied().flatten()
    }

    /// What `FT_Load_Char (face, BYTE)` loaded, or `None` when it failed.
    pub(super) fn loaded_char(&self, byte: u8) -> Option<FT_Pos> {
        match &self.char_codes_as_glyphs {
            None => self.printable(byte),
            Some(loaded) => {
                let index = usize::from(byte.checked_sub(PRINTABLE.start)?);
                loaded.get(index).copied().flatten()
            }
        }
    }

    pub(super) const fn notdef(&self) -> Option<FT_Pos> {
        self.notdef
    }

    pub(super) const fn extents(&self) -> Option<(FT_Pos, FT_Pos)> {
        self.extents
    }
}

struct CachedRecord {
    identity: FileIdentity,
    record: Arc<SizedAsciiRecord>,
}

/// Distinct (face, size, flags) keys stay few: a session opens a handful of
/// faces at a handful of sizes. Past this, start over rather than track age.
const CACHE_CAP: usize = 256;

static RECORDS: Mutex<Option<HashMap<SizedFaceKey, CachedRecord>>> = Mutex::new(None);

/// Real measurements behind [`sized_ascii_record`]; a cache hit does not
/// count.
#[cfg(test)]
static MEASUREMENTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn sized_ascii_measurements() -> usize {
    MEASUREMENTS.load(std::sync::atomic::Ordering::Relaxed)
}

/// KEY's record: the shared one while the file is unchanged, else MEASURE's.
/// Measuring runs outside the lock; two services that miss together both
/// measure, and both results are the same.
pub(super) fn sized_ascii_record<E>(
    key: SizedFaceKey,
    measure: impl FnOnce() -> Result<SizedAsciiRecord, E>,
) -> Result<Arc<SizedAsciiRecord>, E> {
    // An unreadable identity cannot vouch for a cached record.
    let Some(identity) = FileIdentity::for_file(&key.file) else {
        return measure_counted(measure).map(Arc::new);
    };
    if let Some(cached) = RECORDS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|records| records.get(&key))
        .filter(|cached| cached.identity == identity)
    {
        return Ok(Arc::clone(&cached.record));
    }
    let record = Arc::new(measure_counted(measure)?);
    let mut records = RECORDS.lock().unwrap_or_else(PoisonError::into_inner);
    let records = records.get_or_insert_with(HashMap::new);
    if records.len() >= CACHE_CAP {
        records.clear();
    }
    records.insert(
        key,
        CachedRecord {
            identity,
            record: Arc::clone(&record),
        },
    );
    Ok(record)
}

fn measure_counted<E>(
    measure: impl FnOnce() -> Result<SizedAsciiRecord, E>,
) -> Result<SizedAsciiRecord, E> {
    #[cfg(test)]
    MEASUREMENTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    measure()
}

#[cfg(test)]
#[path = "tests/sized_ascii_test.rs"]
mod tests;
