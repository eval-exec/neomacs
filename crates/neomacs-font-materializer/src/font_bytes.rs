//! Read-only font byte backing (`mmap`-first for files, zero heap copy).
//!
//! System font collections on macOS, Linux, and Windows can be tens or hundreds
//! of megabytes (e.g. `Apple Color Emoji.ttc` at ~183 MiB, CJK `.ttc` bundles
//! at 50–180 MiB). Reading them with `std::fs::read` allocates a full private
//! heap `Vec<u8>` every time a caller inspects tiny OpenType tables (`head`,
//! `hhea`, `OS/2`, `GSUB`, `GPOS`) or decodes a single color glyph.
//!
//! [`FontBytes::map_file`] maps regular files read-only through
//! [`memmap2::Mmap`] under an explicit `unsafe` contract (matching
//! `memmap2::MmapOptions::map` and `fontdb::Database::make_shared_face_data`),
//! so only touched pages fault in as clean kernel page-cache memory rather than
//! dirty process heap. [`FontBytes::read_file`] provides a safe owned
//! alternative for callers without that immutability guarantee.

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
    /// Memory-map a font file read-only without copying its payload onto the
    /// heap.
    ///
    /// Regular non-empty files are mapped via [`memmap2::MmapOptions::map`].
    /// Empty files and non-mappable descriptors (such as pipes or special
    /// files) fall back to an owned buffer.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that the file at `path` is not concurrently
    /// modified or truncated by this process or another process while the
    /// returned `FontBytes` (or any clone of it) remains alive. Violating this
    /// precondition can produce undefined behavior or `SIGBUS` on Unix,
    /// identically to [`memmap2::MmapOptions::map`] and
    /// `fontdb::Database::make_shared_face_data`.
    pub unsafe fn map_file(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        if len == 0 {
            return Ok(Self::from_vec(Vec::new()));
        }
        // SAFETY: Upheld by the caller's contract above. If the OS refuses to
        // map a non-regular file, fall back to an owned read.
        match unsafe { memmap2::MmapOptions::new().map(&file) } {
            Ok(mmap) => Ok(Self(Arc::new(FontBytesBacking::Mapped(mmap)))),
            Err(_) => Self::read_file(path),
        }
    }

    /// Safely read a font file into an owned heap buffer.
    ///
    /// Prefer [`Self::map_file`] for immutable installed font assets so large
    /// `.ttc` collections are not duplicated onto the process heap.
    pub fn read_file(path: impl AsRef<Path>) -> io::Result<Self> {
        std::fs::read(path.as_ref()).map(Self::from_vec)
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
    fn map_file_memory_maps_non_empty_regular_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sample.ttf");
        let payload = b"OTTO\x00\x01\x00\x00test-font-bytes";
        #[expect(clippy::disallowed_methods, reason = "test fixture under tempdir")]
        std::fs::write(&path, payload).expect("write fixture");

        // SAFETY: `path` is a private temporary fixture not mutated while mapped.
        let bytes = unsafe { FontBytes::map_file(&path) }.expect("map_file");
        assert!(bytes.is_mapped(), "regular font file must be memory-mapped");
        assert_eq!(&*bytes, payload);
        assert!(format!("{bytes:?}").contains("Mapped"));

        let owned = FontBytes::read_file(&path).expect("read_file");
        assert!(!owned.is_mapped());
        assert_eq!(&*owned, payload);
    }

    #[test]
    fn map_file_handles_empty_and_missing_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let empty_path = dir.path().join("empty.ttf");
        #[expect(clippy::disallowed_methods, reason = "test fixture under tempdir")]
        std::fs::write(&empty_path, b"").expect("write empty file");

        // SAFETY: `empty_path` is a private temporary fixture not mutated while open.
        let empty = unsafe { FontBytes::map_file(&empty_path) }.expect("empty file opens");
        assert!(!empty.is_mapped());
        assert!(empty.is_empty());

        // SAFETY: missing path returns NotFound before creating any mapping.
        let missing = unsafe { FontBytes::map_file(dir.path().join("does-not-exist.ttf")) }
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
