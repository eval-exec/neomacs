//! Font files the native font system registers outside fontdb's directory
//! scan.
//!
//! On macOS and Windows the system catalog starts from
//! `fontdb::Database::load_system_fonts`, which walks a fixed directory
//! list. The native font system also serves files from elsewhere:
//!
//! - Windows lists fonts that MSIX packages share (Windows Terminal's
//!   Cascadia Code and Cascadia Mono live under `C:\Program Files\WindowsApps`)
//!   in the DirectWrite system font set. GDI's `EnumFontFamiliesEx` lists
//!   them too, and GNU Emacs 31.1's w32 backend walks that enumeration
//!   (`w32font_list_family`, `list_all_matching_fonts` in `src/w32font.c`).
//! - macOS lists fonts that a session registers by URL (font managers,
//!   `CTFontManagerRegisterFontsForURL`) among its available fonts. GNU's
//!   macfont backend lists the families of
//!   `CTFontManagerCopyAvailableFontFamilyNames`
//!   (`mac_font_create_available_families` in `src/macfont.m`) and their
//!   faces with `CTFontDescriptorCreateMatchingFontDescriptors`
//!   (`macfont_list`).
//!
//! [`add_registered_font_files`] adds every such file the scan missed,
//! after the scanned faces, so the faces the scan found keep their order.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// A font file path compared the way the platform's file system compares
/// it. NTFS ignores case, and DirectWrite and the directory walk spell
/// `C:\Windows\Fonts` differently. APFS may be case-sensitive, and CoreText
/// reports the spelling the directory walk reads, so macOS compares exactly.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FontFileKey(OsString);

impl FontFileKey {
    pub(crate) fn of(path: &Path) -> Self {
        if cfg!(windows) {
            Self(path.as_os_str().to_ascii_lowercase())
        } else {
            Self(path.as_os_str().to_owned())
        }
    }
}

/// What [`add_unscanned_font_files`] did with a native file list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FontFileAddition {
    /// Files the database had none of, now holding at least one face each.
    pub(crate) added: usize,
    /// Files fontdb could not open, or found no faces in.
    pub(crate) unreadable: usize,
}

/// The files DATABASE's faces were loaded from.
fn database_files(database: &fontdb::Database) -> HashSet<FontFileKey> {
    database
        .faces()
        .filter_map(|face| match &face.source {
            fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => {
                Some(FontFileKey::of(path))
            }
            fontdb::Source::Binary(_) => None,
        })
        .collect()
}

/// Load each of FILES that DATABASE does not already hold, once, in order.
pub(crate) fn add_unscanned_font_files(
    database: &mut fontdb::Database,
    files: impl IntoIterator<Item = PathBuf>,
) -> FontFileAddition {
    let mut held = database_files(database);
    let mut addition = FontFileAddition::default();
    for path in files {
        if !held.insert(FontFileKey::of(&path)) {
            continue;
        }
        let before = database.len();
        match database.load_font_file(&path) {
            Ok(()) if database.len() > before => addition.added += 1,
            // fontdb logs and skips data it cannot parse.
            Ok(()) => {
                addition.unreadable += 1;
                tracing::debug!(
                    target: "font_catalog",
                    path = %path.display(),
                    "native font file has no faces fontdb reads"
                );
            }
            Err(error) => {
                addition.unreadable += 1;
                tracing::debug!(
                    target: "font_catalog",
                    path = %path.display(),
                    %error,
                    "native font file unreadable"
                );
            }
        }
    }
    addition
}

/// Add the native font system's files that the directory scan missed.
pub(crate) fn add_registered_font_files(database: &mut fontdb::Database) {
    match platform::registered_font_files() {
        Ok(files) => {
            let addition = add_unscanned_font_files(database, files);
            tracing::debug!(
                target: "font_catalog",
                added = addition.added,
                unreadable = addition.unreadable,
                "native font files outside the directory scan"
            );
        }
        Err(error) => {
            tracing::warn!(
                target: "font_catalog",
                %error,
                "native font file list unavailable; keeping the directory scan"
            );
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::path::PathBuf;

    use objc2_core_foundation::{CFArray, CFRetained, CFURL, CFURLPathStyle};
    use objc2_core_text::{CTFontCollection, CTFontDescriptor, kCTFontURLAttribute};

    /// The files of CoreText's available-font collection, the collection
    /// GNU's macfont enumerates, in collection order.
    pub(super) fn registered_font_files() -> Result<Vec<PathBuf>, std::convert::Infallible> {
        // SAFETY: no options dictionary is supplied, so there are no untyped
        // generic values for CoreText to interpret.
        let collection = unsafe { CTFontCollection::from_available_fonts(None) };
        // SAFETY: CoreText documents this result as CTFontDescriptor values.
        let Some(descriptors) = (unsafe { collection.matching_font_descriptors() }) else {
            return Ok(Vec::new());
        };
        // SAFETY: as above, every element is a CTFontDescriptor.
        let descriptors =
            unsafe { CFRetained::cast_unchecked::<CFArray<CTFontDescriptor>>(descriptors) };
        Ok(descriptors
            .iter()
            .filter_map(|descriptor| {
                // SAFETY: `kCTFontURLAttribute` is a CoreText attribute key;
                // a present value is a CFURL, checked by the downcast.
                let value = unsafe { descriptor.attribute(kCTFontURLAttribute) }?;
                let url = value.downcast::<CFURL>().ok()?;
                let path = url.file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)?;
                Some(PathBuf::from(path.to_string()))
            })
            .collect())
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory3, IDWriteFontFile,
        IDWriteFontSet, IDWriteLocalFontFileLoader,
    };
    use windows::core::Interface;

    /// The local files of DirectWrite's system font set, which also lists
    /// fonts shared by MSIX packages, in set order. Downloadable fonts that
    /// are not on this machine have no local loader and are skipped.
    pub(super) fn registered_font_files() -> windows::core::Result<Vec<PathBuf>> {
        // SAFETY: `DWriteCreateFactory` has no preconditions.
        let factory: IDWriteFactory3 = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        // SAFETY: the factory is live; the set is an owned reference.
        let set = unsafe { factory.GetSystemFontSet()? };
        // SAFETY: `set` is live for every call below.
        let count = unsafe { set.GetFontCount() };
        let mut files = Vec::new();
        for index in 0..count {
            // One entry that cannot be read costs only that entry.
            match entry_path(&set, index) {
                Ok(Some(path)) => files.push(path),
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(target: "font_catalog", index, %error, "DirectWrite font set entry unreadable");
                }
            }
        }
        Ok(files)
    }

    fn entry_path(set: &IDWriteFontSet, index: u32) -> windows::core::Result<Option<PathBuf>> {
        // SAFETY: `index` is below the set's font count, and `set` is live.
        let file = unsafe { set.GetFontFaceReference(index)?.GetFontFile()? };
        local_path(&file)
    }

    /// FILE's path when its loader is the local file loader.
    fn local_path(file: &IDWriteFontFile) -> windows::core::Result<Option<PathBuf>> {
        // SAFETY: `file` is live; the loader is an owned reference.
        let loader = unsafe { file.GetLoader()? };
        let Ok(local) = loader.cast::<IDWriteLocalFontFileLoader>() else {
            return Ok(None);
        };
        let mut key = std::ptr::null_mut();
        let mut key_size = 0;
        // SAFETY: the out-pointers are valid. DirectWrite keeps the key alive
        // as long as `file`, which outlives every use below.
        unsafe { file.GetReferenceKey(&mut key, &mut key_size)? };
        // SAFETY: `key` and `key_size` came from this file's loader.
        let len = unsafe { local.GetFilePathLengthFromKey(key, key_size)? };
        let mut path = vec![0_u16; len as usize + 1];
        // SAFETY: `path` holds the length DirectWrite reported plus the
        // terminating NUL it writes.
        unsafe { local.GetFilePathFromKey(key, key_size, &mut path)? };
        path.truncate(len as usize);
        Ok(Some(PathBuf::from(OsString::from_wide(&path))))
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    /// No native font system to consult.
    pub(super) fn registered_font_files()
    -> Result<Vec<std::path::PathBuf>, std::convert::Infallible> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
#[path = "tests/native_files_test.rs"]
mod tests;
