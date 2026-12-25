//! Read-only font byte backing (`mmap`-first for files, zero heap copy).
//!
//! System font collections on macOS, Linux, and Windows can be tens or hundreds
//! of megabytes (e.g. `Apple Color Emoji.ttc` at ~183 MiB, CJK `.ttc` bundles
//! at 50–180 MiB). Reading them with `std::fs::read` allocates a full private
//! heap `Vec<u8>` every time a caller inspects tiny OpenType tables (`head`,
//! `hhea`, `OS/2`, `GSUB`, `GPOS`) or decodes a single color glyph.
//!
//! [`FontBytes`] maps regular files read-only through [`memmap2::Mmap`] so only
//! the touched pages fault in as clean kernel page-cache memory rather than
//! dirty process heap.

use std::fmt;
use std::fs::File;
use std::io;
use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

/// Immutable, cheaply cloneable font byte storage.
#[derive(Clone)]
pub struct FontBytes(Arc<FontBytesBacking>);

enum FontBytesBacking {
    Mapped(memmap2::Mmap),
    Owned(Arc<Vec<u8>>),
}

impl FontBytes {
    /// Open a font file on disk without copying its payload onto the heap.
    ///
    /// Regular non-empty files are memory-mapped read-only. Empty files and
    /// non-mappable descriptors (such as pipes or special files) fall back to
    /// an owned buffer.
    pub fn open_file(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        if len == 0 {
            return Ok(Self::from_vec(Vec::new()));
        }
        // SAFETY: Mirrors `fontdb::Database::load_font_file` and
        // `make_shared_face_data`: font assets are read-only files and callers
        // receive only an immutable `&[u8]` slice. If mapping fails (for
        // example on a non-regular file), fall back to `std::fs::read`.
        match unsafe { memmap2::MmapOptions::new().map(&file) } {
            Ok(mmap) => Ok(Self(Arc::new(FontBytesBacking::Mapped(mmap)))),
            Err(_) => std::fs::read(path).map(Self::from_vec),
        }
    }

    /// Wrap owned in-memory font bytes.
    #[must_use]
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        Self::from_arc(Arc::new(bytes))
    }

    /// Wrap shared in-memory font bytes without copying.
    #[must_use]
    pub fn from_arc(bytes: Arc<Vec<u8>>) -> Self {
        Self(Arc::new(FontBytesBacking::Owned(bytes)))
    }

    /// View the underlying immutable bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match self.0.as_ref() {
            FontBytesBacking::Mapped(mmap) => mmap,
            FontBytesBacking::Owned(vec) => vec,
        }
    }

    /// Whether this backing is a read-only OS file mapping rather than a heap
    /// buffer.
    #[must_use]
    pub fn is_mapped(&self) -> bool {
        matches!(self.0.as_ref(), FontBytesBacking::Mapped(_))
    }
}

impl Deref for FontBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_bytes()
    }
}

impl AsRef<[u8]> for FontBytes {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl fmt::Debug for FontBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.as_ref() {
            FontBytesBacking::Mapped(mmap) => f
                .debug_struct("FontBytes::Mapped")
                .field("len", &mmap.len())
                .finish(),
            FontBytesBacking::Owned(vec) => f
                .debug_struct("FontBytes::Owned")
                .field("len", &vec.len())
                .finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_file_memory_maps_non_empty_regular_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sample.ttf");
        let payload = b"OTTO\x00\x01\x00\x00test-font-bytes";
        std::fs::write(&path, payload).expect("write fixture");

        let bytes = FontBytes::open_file(&path).expect("open_file");
        assert!(bytes.is_mapped(), "regular font file must be memory-mapped");
        assert_eq!(&*bytes, payload);
        assert!(format!("{bytes:?}").contains("Mapped"));
    }

    #[test]
    fn open_file_handles_empty_and_missing_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let empty_path = dir.path().join("empty.ttf");
        std::fs::write(&empty_path, b"").expect("write empty file");

        let empty = FontBytes::open_file(&empty_path).expect("empty file opens");
        assert!(!empty.is_mapped());
        assert!(empty.is_empty());

        let missing = FontBytes::open_file(dir.path().join("does-not-exist.ttf"))
            .expect_err("missing file must error");
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn from_arc_shares_owned_bytes_without_mapping() {
        let shared = Arc::new(vec![1u8, 2, 3, 4]);
        let ptr = shared.as_ptr();
        let bytes = FontBytes::from_arc(Arc::clone(&shared));
        assert!(!bytes.is_mapped());
        assert_eq!(bytes.as_ptr(), ptr);
        assert_eq!(&*bytes, &[1, 2, 3, 4]);
    }
}
