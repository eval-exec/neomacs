//! Memory-mapped pdump image primitives.
//!
//! GNU Emacs's pdumper does not read a serialized payload and rebuild the Lisp
//! heap.  It maps a dump image, validates the build fingerprint, then applies
//! relocations to sections that already contain heap-shaped objects.  This
//! module is the Neomacs image-format boundary for that design: a fixed header,
//! section table, fingerprint, checksum, and an mmap-backed owner that exposes
//! section bytes directly from the mapped file.

use std::fs::File;
use std::io::Write;
use std::path::Path;

use bytemuck::{Pod, Zeroable};
use memmap2::{MmapMut, MmapOptions};
use sha2::{Digest, Sha256};

use super::{DumpError, fingerprint_bytes, hex_string};

const MMAP_MAGIC: [u8; 16] = *b"NEOMMAPDUMP\0\0\0\0\0";
// 7: hash tables encode as insertion-ordered (key, value, snapshot) triples
// in the object stream. ANY object-codec change must bump this — a stale
// same-version file passes the header check and then misparses into memory
// unsafety (the advice-stack test cache found this the hard way).
// v12: Symbol-class fixup words are BAKED as tagged Value::symbol bits over
// the dump-local id (previously raw ids rewritten at load). The bump lives at
// the TOP-LEVEL gate so a mismatched image is refused before
// load_symbol_table_section irreversibly interns ~18K names.
// v13: relocation target words are BAKED as absolute pointers for a planned
// map base recorded in the header; the loader attempts MAP_FIXED_NOREPLACE
// at that base and on a hit skips the 305K-entry relocation walk (and never
// reads the section body). The fallback delta-applies. planned_base == 0 is
// the defensive "unbaked" sentinel: words hold heap-relative targets and the
// legacy absolute apply runs.
// v14: BytecodeExtras relayout for lazy stubs — gnu_rel/const_rel are
// object-relative, const_count added, presence via BC_FLAG_HAS_GNU.
// v15: lazy-stub ByteCodeFunction bytes are BAKED into extras-bearing
// bytecode struct spans at dump time (loader writes nothing there), guarded
// by the stub layout witness header field. A v14 image's struct spans are
// zeros — NOT a valid stub — so the version gate must refuse them before
// the loader trusts baked bytes.
// v16: `ByteCodeObj` grew the two `aref` slot-object words after `data`
// (relocated value words, nil when never created), which moves every
// bytecode extras region by 16 bytes.
// v17: bytecode extras carry full-width depth and explicit parameter kind.
// v18: sequential physical charset IDs invalidate old allocator snapshots.
// v19: `ByteCodeObj::slot_objects` gained `doc_string` (+8 bytes, shifting
// bytecode extras), and mapped bytecode `constants_object` vectors carry
// `VecLikeHeader::FLAG_BYTECODE_CONSTANTS`.
const MMAP_FORMAT_VERSION: u32 = 19;

/// The address every production image plans to map at. Above the worst-case
/// mmap_rnd_bits=32 PIE window top (0x6555_5555_4000) and the ASAN shadow
/// ceiling (0x6000_0000_0000), ~7 TiB below the worst-case descending
/// mmap_base region — collisions are EEXIST-safe (MAP_FIXED_NOREPLACE) and
/// land on the delta fallback. 39-bit-VA hosts can never map it and fall
/// back permanently. One constant for all images: production loads exactly
/// one image per process, so per-image bases would only complicate the
/// bootstrap-chain fallback story. Note: baking fixes the Lisp heap address
/// across runs (GNU pdumper keeps ASLR) — a deliberate, documented trade.
pub(crate) const PLANNED_MAP_BASE: u64 = 0x6900_0000_0000;
const SECTION_ALIGN: u64 = 8;
const RELOCATION_TAG_BITS: u64 = 4;
const RELOCATION_TAG_MASK: u64 = (1 << RELOCATION_TAG_BITS) - 1;

#[repr(u32)]
#[derive(
    Clone, Copy, Debug, Eq, PartialEq, num_enum::IntoPrimitive, num_enum::TryFromPrimitive,
)]
pub enum DumpSectionKind {
    Metadata = 1,
    HeapImage = 2,
    Roots = 3,
    Relocations = 4,
    ObjectStarts = 5,
    EmacsRelocations = 6,
    RuntimeState = 7,
    SymbolTable = 8,
    Obarray = 10,
    Autoloads = 11,
    CharsetRegistry = 12,
    CodingSystems = 13,
    FaceTable = 14,
    Buffers = 15,
    RuntimeManagers = 16,
    ObjectExtra = 17,
    ValueRelocations = 18,
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct ImageSection<'a> {
    pub kind: DumpSectionKind,
    pub flags: u32,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ImageRelocation {
    pub location_offset: u64,
    pub addend: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct DumpImageHeader {
    magic: [u8; 16],
    version: u32,
    header_size: u32,
    section_count: u32,
    reserved0: u32,
    fingerprint: [u8; 32],
    checksum: [u8; 32],
    file_len: u64,
    section_table_offset: u64,
    section_table_len: u64,
    payload_offset: u64,
    flags: u64,
    /// v13: absolute address the relocation words were baked for (0 = unbaked).
    /// The LOADER trusts this field, never its own compiled-in constant —
    /// unstamped dev binaries share a placeholder fingerprint, so a constant
    /// changed between builds would otherwise map at the wrong base.
    planned_base: u64,
    /// v15: FNV-1a of the canonical baked-stub template bytes
    /// (`mapped_heap::stub_layout_witness`). Baked `ByteCodeFunction` bytes
    /// make repr(Rust) layout part of the image contract; the fingerprint
    /// cannot police it (unstamped builds share a placeholder), so a
    /// mismatch here REJECTS the image cleanly instead of letting the
    /// publish-site drop interpret foreign-layout bytes.
    stub_layout_witness: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct DumpImageSection {
    kind: u32,
    flags: u32,
    offset: u64,
    len: u64,
    reserved: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct DumpImageRelocation {
    packed: u64,
}

const HEADER_SIZE: usize = std::mem::size_of::<DumpImageHeader>();
const SECTION_SIZE: usize = std::mem::size_of::<DumpImageSection>();
const RELOCATION_SIZE: usize = std::mem::size_of::<DumpImageRelocation>();

/// The image mapping's owner. Production hits map raw at the planned base
/// (memmap2 cannot request an address); everything else keeps MmapMut.
/// MAP_PRIVATE is load-bearing in both arms: the placeholder pass writes
/// live process-local pointers into mapped objects, and MAP_SHARED would
/// persist them into the file.
enum ImageMapping {
    Anywhere(MmapMut),
    /// Raw-mmap'd (Linux only — the planned-base attempt is a Linux
    /// mechanism; every other platform maps anywhere and delta-applies):
    /// `len` is the LOGICAL file length, not page-rounded, so the header
    /// `file_len` check holds unchanged.
    #[cfg(target_os = "linux")]
    Fixed {
        ptr: *mut u8,
        len: usize,
    },
}

impl ImageMapping {
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        match self {
            Self::Anywhere(mmap) => mmap.len(),
            #[cfg(target_os = "linux")]
            Self::Fixed { len, .. } => *len,
        }
    }

    #[doc(hidden)]
    pub fn as_ptr(&self) -> *const u8 {
        match self {
            Self::Anywhere(mmap) => mmap.as_ptr(),
            #[cfg(target_os = "linux")]
            Self::Fixed { ptr, .. } => *ptr,
        }
    }

    #[doc(hidden)]
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        match self {
            Self::Anywhere(mmap) => mmap.as_mut_ptr(),
            #[cfg(target_os = "linux")]
            Self::Fixed { ptr, .. } => *ptr,
        }
    }

    #[doc(hidden)]
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: both arms own a live mapping of exactly `len` logical bytes
        // for as long as `self` lives.
        unsafe { std::slice::from_raw_parts(self.as_ptr(), self.len()) }
    }
}

impl Drop for ImageMapping {
    fn drop(&mut self) {
        // Dropping MUST really unmap: a fingerprint-rejected first candidate
        // would otherwise poison the planned base for every later candidate
        // in the same process.
        #[cfg(target_os = "linux")]
        if let Self::Fixed { ptr, len } = self {
            // SAFETY: ptr/len are the live mapping this arm owns; munmap
            // rounds the length up to page granularity itself.
            unsafe {
                libc::munmap((*ptr).cast(), *len);
            }
        }
    }
}

#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct LoadedMmapImage {
    mmap: ImageMapping,
    sections: Vec<DumpImageSection>,
    /// True when the mapping landed exactly at the header's planned base —
    /// the relocation words are already final and the walk is skipped.
    fixed_at_planned_base: bool,
    planned_base: u64,
}

impl LoadedMmapImage {
    #[doc(hidden)]
    pub fn section(&self, kind: DumpSectionKind) -> Option<&[u8]> {
        let section = self
            .sections
            .iter()
            .find(|section| section.kind == u32::from(kind))?;
        Some(
            &self.mmap.bytes()
                [section.offset as usize..section.offset as usize + section.len as usize],
        )
    }

    /// All validated section ranges, including duplicate kinds. The runtime
    /// preflight must inspect every entry rather than the first-match view.
    pub(crate) fn sections(&self) -> impl Iterator<Item = (u32, &[u8])> {
        self.sections.iter().map(|section| {
            let start = section.offset as usize;
            let end = start + section.len as usize;
            (section.kind, &self.mmap.bytes()[start..end])
        })
    }

    /// Writable address of `kind`.
    ///
    /// memmap2 0.9.11 has no inherent `MmapMut::as_ptr`. Calling `as_ptr` on
    /// the anywhere arm derefs to `<[u8]>::as_ptr`, and `cast_mut` then
    /// writes through a SharedReadOnly tag. `as_mut_ptr` takes `&mut self`
    /// and returns the mutable mapping pointer. `MmapRaw::map_raw` is not a
    /// substitute: it is `MAP_SHARED`, and this image must stay `MAP_PRIVATE`
    /// so placeholder writes do not persist into the file.
    #[doc(hidden)]
    pub fn section_mut_ptr(&mut self, kind: DumpSectionKind) -> Option<(*mut u8, usize)> {
        let section = self
            .sections
            .iter()
            .find(|section| section.kind == u32::from(kind))?;
        let start = section.offset as usize;
        let len = section.len as usize;
        let base = self.mmap.as_mut_ptr();
        // SAFETY: `start` is a section offset validated against the mapping
        // length when the section table was read. The returned pointer is
        // used after this borrow ends; its provenance is the mutable map.
        Some((unsafe { base.add(start) }, len))
    }

    #[doc(hidden)]
    pub fn apply_relocations(&mut self) -> Result<(), DumpError> {
        if self.fixed_at_planned_base {
            // The mapping landed at the base the words were baked for: every
            // relocation target is already final. No per-entry section reads
            // (the 2.33MB body stays untouched page cache), zero word writes.
            tracing::debug!("pdump mapped at planned base; relocation walk skipped");
            return Ok(());
        }
        let Ok(reloc_section) = self.section_bounds(DumpSectionKind::Relocations) else {
            return Ok(());
        };
        if !reloc_section.len().is_multiple_of(RELOCATION_SIZE) {
            return Err(DumpError::ImageFormatError(format!(
                "relocation section length {} is not a multiple of {RELOCATION_SIZE}",
                reloc_section.len()
            )));
        }
        let heap = self.section_bounds(DumpSectionKind::HeapImage)?;
        let heap_len = heap.end - heap.start;
        let word = std::mem::size_of::<usize>();
        if heap_len < word {
            return Err(DumpError::ImageFormatError(
                "heap image too small to hold a relocated word".into(),
            ));
        }
        // Trust model (v13): on the PLANNED-BASE HIT PATH above, 305,768
        // baked words are trusted with zero per-word validation — like GNU's
        // dump_do_dump_reloc — and the body checksum is skipped by design, so
        // a bit-flipped word in a user-writable cache file surfaces as a wild
        // pointer, not a clean ImageFormatError. The bounds checks BELOW are
        // therefore the validation story only for the fallback paths; the
        // audit story for the hit path is NEOVM_PDUMP_NO_FIXED_MAP=1 (full
        // delta-apply validation, exercised continuously by in-process test
        // double-loads and a CI lane).
        //
        // v15 extends the trusted surface to the BAKED STUB BYTES in every
        // extras-bearing bytecode struct span — on ALL paths, hit and
        // fallback alike (no relocation ever targets them, so the delta walk
        // never validates them either). Their guards are the stub layout
        // witness in the header (cross-binary layout) and the byte-wise
        // template comparison in the stub-finalize pass (per-object
        // corruption, release mode included).
        let max_location = (heap_len - word) as u64;
        let planned_base = self.planned_base;
        let base = self.mmap.as_mut_ptr();
        // Safety: section ranges were validated against the mapping length
        // when the section table was read.
        let heap_base = unsafe { base.add(heap.start) };
        let heap_addr = heap_base as usize;
        // Baked images (v13, planned_base != 0): words hold
        // planned + heap_file_offset + target + tag; rebase to the actual
        // mapping. Unbaked images (sentinel 0, hand-built tests): words hold
        // heap-relative targets; the legacy absolute apply runs. Bounds are
        // explicit non-wrapping compares at both edges — a corrupt small word
        // must not usize-underflow past the check, and the baked residue
        // legitimately exceeds heap_len by up to the tag mask.
        let baked_floor = (planned_base as usize)
            .checked_add(heap.start)
            .ok_or_else(|| {
                DumpError::ImageFormatError("planned base + heap offset overflows".into())
            })?;
        for relocation_offset in (reloc_section.start..reloc_section.end).step_by(RELOCATION_SIZE) {
            // Read through the same raw provenance the write below uses.
            let relocation = unsafe {
                base.add(relocation_offset)
                    .cast::<DumpImageRelocation>()
                    .read_unaligned()
            };
            let location_offset = relocation.packed >> RELOCATION_TAG_BITS;
            let addend = (relocation.packed & RELOCATION_TAG_MASK) as usize;
            if location_offset > max_location {
                return Err(DumpError::ImageFormatError(format!(
                    "relocation location {location_offset} exceeds heap image length {heap_len}"
                )));
            }
            let location = unsafe { heap_base.add(location_offset as usize).cast::<usize>() };
            let current = unsafe { location.read_unaligned() };
            let new_word = if planned_base != 0 {
                if current < baked_floor {
                    return Err(DumpError::ImageFormatError(format!(
                        "baked relocation word {current:#x} is below the planned heap base {baked_floor:#x}"
                    )));
                }
                let residue = current - baked_floor;
                if residue > heap_len + RELOCATION_TAG_MASK as usize {
                    return Err(DumpError::ImageFormatError(format!(
                        "baked relocation residue {residue} exceeds heap image length {heap_len}"
                    )));
                }
                // residue = target + tag; the delta between page-aligned
                // bases cannot disturb tag bits 0-3.
                heap_addr + residue
            } else {
                if current > heap_len {
                    return Err(DumpError::ImageFormatError(format!(
                        "relocation target {current} exceeds heap image length {heap_len}"
                    )));
                }
                heap_addr + current + addend
            };
            unsafe { location.write_unaligned(new_word) };
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn section_bounds(
        &self,
        kind: DumpSectionKind,
    ) -> Result<std::ops::Range<usize>, DumpError> {
        let section = self
            .sections
            .iter()
            .find(|section| section.kind == u32::from(kind))
            .ok_or_else(|| DumpError::ImageFormatError(format!("missing {kind:?} section")))?;
        let start = section.offset as usize;
        let end = start + section.len as usize;
        Ok(start..end)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn contains_ptr(&self, ptr: *const u8) -> bool {
        let ptr = ptr as usize;
        self.mapped_range().contains(&ptr)
    }

    #[allow(dead_code)]
    // grandfathered when dead_code lint was enabled; delete or wire up
    // Bounds alone grant no lifetime: Rows captures these only from Context's
    // actual process-retained &'static image. Temporary image bounds refuse.
    #[doc(hidden)]
    pub fn rows_mapping_address_range(&self) -> std::ops::Range<usize> {
        self.mapped_range()
    }

    #[doc(hidden)]
    pub fn mapped_range(&self) -> std::ops::Range<usize> {
        let start = self.mmap.as_ptr() as usize;
        start..start + self.mmap.len()
    }
}

/// Rewrite each relocation target word from its heap-relative target to the
/// absolute pointer valid at [`PLANNED_MAP_BASE`]: planned + heap_file_offset +
/// target + tag-addend. The relocation section itself is unchanged — it
/// remains the fallback's worklist (which then delta-applies) and the audit
/// surface.
fn bake_relocations_at_planned_base(
    bytes: &mut [u8],
    section_headers: &[DumpImageSection],
) -> Result<(), DumpError> {
    let find = |kind: DumpSectionKind| {
        section_headers
            .iter()
            .find(|section| section.kind == u32::from(kind))
            .map(|section| (section.offset as usize, section.len as usize))
    };
    let Some((reloc_start, reloc_len)) = find(DumpSectionKind::Relocations) else {
        return Ok(());
    };
    let Some((heap_start, heap_len)) = find(DumpSectionKind::HeapImage) else {
        return Ok(());
    };
    if !reloc_len.is_multiple_of(RELOCATION_SIZE) {
        return Err(DumpError::ImageFormatError(
            "relocation section length is not a multiple of the entry size at bake time".into(),
        ));
    }
    let word = std::mem::size_of::<usize>();
    for offset in (reloc_start..reloc_start + reloc_len).step_by(RELOCATION_SIZE) {
        let packed = u64::from_ne_bytes(bytes[offset..offset + 8].try_into().expect("entry"));
        let location_offset = (packed >> RELOCATION_TAG_BITS) as usize;
        let addend = (packed & RELOCATION_TAG_MASK) as usize;
        if location_offset > heap_len - word {
            return Err(DumpError::ImageFormatError(format!(
                "relocation location {location_offset} exceeds heap image length {heap_len} at bake time"
            )));
        }
        let loc = heap_start + location_offset;
        let target = usize::from_ne_bytes(bytes[loc..loc + word].try_into().expect("word"));
        if target > heap_len {
            return Err(DumpError::ImageFormatError(format!(
                "relocation target {target} exceeds heap image length {heap_len} at bake time"
            )));
        }
        let baked = PLANNED_MAP_BASE as usize + heap_start + target + addend;
        bytes[loc..loc + word].copy_from_slice(&baked.to_ne_bytes());
    }
    Ok(())
}

#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn write_image(path: &Path, sections: &[ImageSection<'_>]) -> Result<(), DumpError> {
    if sections.is_empty() {
        return Err(DumpError::ImageFormatError(
            "mmap pdump image must contain at least one section".to_string(),
        ));
    }

    let section_table_offset = HEADER_SIZE as u64;
    let section_table_len = (sections.len() * SECTION_SIZE) as u64;
    let payload_offset = align_up(section_table_offset + section_table_len, SECTION_ALIGN);

    let mut section_headers = Vec::with_capacity(sections.len());
    let mut cursor = payload_offset;
    for section in sections {
        cursor = align_up(cursor, SECTION_ALIGN);
        section_headers.push(DumpImageSection {
            kind: u32::from(section.kind),
            flags: section.flags,
            offset: cursor,
            len: section.bytes.len() as u64,
            reserved: 0,
        });
        cursor = cursor
            .checked_add(section.bytes.len() as u64)
            .ok_or_else(|| DumpError::ImageFormatError("pdump image length overflow".into()))?;
    }

    let file_len = cursor as usize;
    let mut bytes = vec![0u8; file_len];

    for (idx, section_header) in section_headers.iter().enumerate() {
        let start = section_table_offset as usize + idx * SECTION_SIZE;
        bytes[start..start + SECTION_SIZE].copy_from_slice(bytemuck::bytes_of(section_header));
    }
    for (section, section_header) in sections.iter().zip(section_headers.iter()) {
        let start = section_header.offset as usize;
        let end = start + section_header.len as usize;
        bytes[start..end].copy_from_slice(section.bytes);
    }

    // Post-layout bake: rewrite every relocation target word as the absolute
    // pointer it will hold when the file maps at PLANNED_MAP_BASE. This must
    // run here — section file offsets are only assigned above — and before
    // checksum_body so the checksum covers the baked bytes.
    bake_relocations_at_planned_base(&mut bytes, &section_headers)?;

    let checksum = checksum_body(&bytes);
    let header = DumpImageHeader {
        magic: MMAP_MAGIC,
        version: MMAP_FORMAT_VERSION,
        header_size: HEADER_SIZE as u32,
        section_count: sections.len() as u32,
        reserved0: 0,
        fingerprint: fingerprint_bytes(),
        checksum,
        file_len: file_len as u64,
        section_table_offset,
        section_table_len,
        payload_offset,
        flags: 0,
        planned_base: PLANNED_MAP_BASE,
        stub_layout_witness: super::mapped_heap::stub_layout_witness(),
    };
    bytes[..HEADER_SIZE].copy_from_slice(bytemuck::bytes_of(&header));

    // GNU's `dump-emacs-portable` expands the name and then opens the target
    // with `emacs_open (filename, O_RDWR | O_TRUNC | O_CREAT, 0666)`
    // (src/pdumper.c:4200, inside Fdump_emacs_portable at :4075).  That open
    // follows a symlink in the final path component, truncates an existing
    // file in place -- so the existing inode, its mode and its owner all
    // survive -- and creates a missing file with 0666 & ~umask.
    //
    // We keep tempfile + atomic rename instead of GNU's in-place truncate on
    // purpose: another process may have the dump mapped, and truncating the
    // live inode under its mappings faults it.  The deliberate cost of that
    // trade-off is inode identity: a rename installs a fresh inode, so hard
    // links to the previous dump keep the old image.  Everything GNU exposes
    // about the named path is preserved:
    //   * follow the final symlink chain and place the temp file beside the
    //     resolved target, so the link survives and its target is replaced
    //     (the rename must land on the target, not on the link);
    //   * when the target already exists, keep its mode -- including the
    //     kernel's drop of setid bits on a write by a caller without
    //     CAP_FSETID -- and its owner where the caller may set it, instead
    //     of 0666 & ~umask;
    //   * GNU opens the target O_RDWR, so a target the caller cannot open
    //     for read+write fails the same way; probe without O_TRUNC.
    let target = resolve_dump_target(path)?;
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let existing = std::fs::metadata(&target).ok();
    if existing.is_some() {
        // Match GNU's O_RDWR permission gate without truncating; the
        // rename below would otherwise replace a file GNU refuses to open.
        #[expect(
            clippy::disallowed_methods,
            reason = "GNU-compatible O_RDWR permission probe; the image itself is staged and renamed, not written in place."
        )]
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&target)?;
    }
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = existing
            .as_ref()
            .map_or(0o666, |meta| meta.permissions().mode() & 0o7777);
        // For a new target this is GNU's open(..., 0666) masked by the umask
        // (the r2 fix: tempfile applies the umask at creation exactly like
        // the plain open).  For an existing target the umask may narrow this
        // request; the target's exact mode is set before the write below.
        builder.permissions(std::fs::Permissions::from_mode(mode));
    }
    let mut file = builder.tempfile_in(parent)?;
    #[cfg(unix)]
    if let Some(meta) = existing.as_ref() {
        use std::os::unix::fs::PermissionsExt;
        // GNU truncates the existing inode in place, so the kernel strips
        // S_ISUID -- and S_ISGID when group-exec is set -- from a regular
        // file written by a caller without CAP_FSETID
        // (fs/attr.c:setattr_should_drop_suidgid).  Put the temp inode in
        // the target's exact mode before the image is written (fchmod is
        // not umask-masked), so that same kernel rule runs here with the
        // real capability set; the mode left after the write is the one to
        // install.  A fixed restore of the pre-dump mode would keep 4755
        // where GNU's write ends at 0755 for a non-root caller.
        let target_mode = meta.permissions().mode() & 0o7777;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(target_mode))
            .map_err(DumpError::write_io)?;
    }
    // Everything from here on is the write phase of GNU's two report sites:
    // the target open above is "Opening dump output" (src/pdumper.c:4204),
    // while producing the image is "Could not write to dump file" (:4348).
    // The temp file stands in for GNU's single buffered emacs_write, so its
    // write/flush/fsync/rename failures keep the write action.
    // Write through the raw `File`: tempfile's `NamedTempFile` Write impl
    // re-wraps the error with the temp path, which drops the OS errno that
    // GNU's report_file_error DATA is built from (EFBIG became EIO).
    file.as_file_mut()
        .write_all(&bytes)
        .map_err(DumpError::write_io)?;
    file.as_file_mut().flush().map_err(DumpError::write_io)?;
    file.as_file().sync_all().map_err(DumpError::write_io)?;
    #[cfg(unix)]
    if let Some(meta) = existing.as_ref() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // Capture the kernel's post-write verdict before the chown, which
        // can drop setid bits again (a chown clears S_ISUID even when the
        // uid/gid are unchanged).  GNU keeps the owner because it writes
        // the inode in place; restore it where the caller has the privilege
        // and re-apply exactly the mode the kernel left.  A new target
        // keeps r2's 0666 & ~umask.
        let after_write = file
            .as_file()
            .metadata()
            .map_err(DumpError::write_io)?
            .permissions()
            .mode()
            & 0o7777;
        let _ = std::os::unix::fs::chown(file.path(), Some(meta.uid()), Some(meta.gid()));
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(after_write))
            .map_err(DumpError::write_io)?;
    }
    neomacs_atomic_publish::publish_staged_tempfile(file, &target)
        .map_err(|err| DumpError::write_io(err.into_io_error()))?;
    Ok(())
}

/// Follow a symlink chain in the final path component the way open(2) does
/// when GNU's dump writer opens its target, so the temp file and the rename
/// target are the real file the link names rather than the link itself.
/// Bounded at the kernel's 40-hop ELOOP limit.  A missing last component is
/// returned as is: open(O_CREAT) would create it, and the rename does too.
fn resolve_dump_target(path: &Path) -> Result<std::path::PathBuf, DumpError> {
    let mut target = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = std::fs::read_link(&target)?;
                target = if link.is_absolute() {
                    link
                } else {
                    target
                        .parent()
                        .map(|parent| parent.join(&link))
                        .unwrap_or(link)
                };
            }
            Ok(_) | Err(_) => return Ok(target),
        }
    }
    Err(DumpError::from(std::io::Error::other(
        "dump target: too many levels of symbolic links",
    )))
}

pub(crate) fn relocation_section_bytes(relocations: &[ImageRelocation]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(relocations.len() * RELOCATION_SIZE);
    for relocation in relocations {
        assert!(u64::from(relocation.addend) <= RELOCATION_TAG_MASK);
        assert!(relocation.location_offset <= (u64::MAX >> RELOCATION_TAG_BITS));
        let raw = DumpImageRelocation {
            packed: (relocation.location_offset << RELOCATION_TAG_BITS)
                | u64::from(relocation.addend),
        };
        bytes.extend_from_slice(bytemuck::bytes_of(&raw));
    }
    bytes
}

/// Test support: flood one section's on-disk payload with 0xFF, leaving the
/// header and section table intact. Corruption tests can no longer
/// round-trip loaded sections through `write_image` — its bake sweep rejects
/// The on-disk header size, so tests can address trailing header fields
/// (the stub layout witness is the last u64) without duplicating layout.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn header_size_for_test() -> usize {
    HEADER_SIZE
}

/// invalid relocation shapes at write time (by design), and re-writing an
/// already-baked heap would double-bake — so they corrupt the file directly.
#[cfg(test)]

pub(crate) fn corrupt_section_on_disk_for_test(
    path: &Path,
    kind: DumpSectionKind,
) -> Result<(), DumpError> {
    let mut bytes = std::fs::read(path)?;
    if bytes.len() < HEADER_SIZE {
        return Err(DumpError::BadMagic);
    }
    let header = *bytemuck::from_bytes::<DumpImageHeader>(&bytes[..HEADER_SIZE]);
    let table_start = header.section_table_offset as usize;
    for idx in 0..header.section_count as usize {
        let start = table_start + idx * SECTION_SIZE;
        let section =
            *bytemuck::from_bytes::<DumpImageSection>(&bytes[start..start + SECTION_SIZE]);
        if section.kind == u32::from(kind) {
            let payload_start = section.offset as usize;
            let payload_end = payload_start + section.len as usize;
            bytes[payload_start..payload_end].fill(0xFF);
            #[expect(
                clippy::disallowed_methods,
                reason = "direct fn in corrupt_section_on_disk_for_test: run-owned diagnostic, cache, fixture, or lock data, not a shipped artifact."
            )]
            std::fs::write(path, &bytes)?;
            return Ok(());
        }
    }
    Err(DumpError::ImageFormatError(format!(
        "section {kind:?} not present to corrupt"
    )))
}

#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn load_image(path: &Path) -> Result<LoadedMmapImage, DumpError> {
    let file = File::open(path)?;
    let (mapping, fixed_at_planned_base) = map_image_file(&file)?;
    validate_image(mapping, fixed_at_planned_base)
}

/// Map the image, attempting the planned base first on Linux. The hit
/// condition is `returned address == planned base`, never mere success:
/// kernels < 4.17, qemu-user, and some seccomp profiles silently degrade
/// MAP_FIXED_NOREPLACE to a hint, and skipping relocations on a
/// wrong-address mapping is UB at the first heap dereference. A mapping
/// returned at the wrong address is still a valid anywhere-map and is KEPT
/// for the delta fallback (no second mmap).
fn map_image_file(file: &File) -> Result<(ImageMapping, bool), DumpError> {
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("NEOVM_PDUMP_NO_FIXED_MAP").is_none()
            && let Some(planned_base) = peek_planned_base(file)?
        {
            use std::os::fd::AsRawFd;
            let len = file.metadata()?.len() as usize;
            // SAFETY: fd is open; the address is a plain hint made exclusive
            // by MAP_FIXED_NOREPLACE (never MAP_FIXED — no clobbering).
            let ret = unsafe {
                libc::mmap(
                    planned_base as *mut libc::c_void,
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_FIXED_NOREPLACE,
                    file.as_raw_fd(),
                    0,
                )
            };
            if ret != libc::MAP_FAILED {
                let hit = ret as u64 == planned_base;
                if !hit {
                    // Hint degradation: keep the mapping, take the fallback.
                    tracing::info!(
                        planned_base,
                        actual = ret as u64,
                        "pdump fixed map degraded to a hint; delta-applying relocations"
                    );
                }
                return Ok((
                    ImageMapping::Fixed {
                        ptr: ret.cast(),
                        len,
                    },
                    hit,
                ));
            }
            let errno = std::io::Error::last_os_error();
            tracing::info!(
                planned_base,
                %errno,
                "pdump fixed map unavailable (occupied base or unsupported);                  mapping anywhere and delta-applying relocations"
            );
        }
    }
    let mmap = unsafe { MmapOptions::new().map_copy(file)? };
    Ok((ImageMapping::Anywhere(mmap), false))
}

/// Read version + planned base from the file header without mapping.
/// Returns None when the image is unbaked (planned_base 0), pre-v13, or too
/// short — full validation happens later on whatever mapping results.
#[cfg(target_os = "linux")]
fn peek_planned_base(file: &File) -> Result<Option<u64>, DumpError> {
    use std::os::unix::fs::FileExt;
    let mut head = [0u8; HEADER_SIZE];
    if file.read_at(&mut head, 0)? != HEADER_SIZE {
        return Ok(None);
    }
    let header = *bytemuck::from_bytes::<DumpImageHeader>(&head);
    if header.magic != MMAP_MAGIC || header.version != MMAP_FORMAT_VERSION {
        return Ok(None);
    }
    Ok((header.planned_base != 0).then_some(header.planned_base))
}

fn validate_image(
    mmap: ImageMapping,
    fixed_at_planned_base: bool,
) -> Result<LoadedMmapImage, DumpError> {
    if mmap.len() < HEADER_SIZE {
        return Err(DumpError::BadMagic);
    }

    let header = *bytemuck::from_bytes::<DumpImageHeader>(&mmap.bytes()[..HEADER_SIZE]);
    if header.magic != MMAP_MAGIC {
        return Err(DumpError::BadMagic);
    }
    if header.version != MMAP_FORMAT_VERSION {
        return Err(DumpError::UnsupportedVersion(header.version));
    }
    if header.header_size != HEADER_SIZE as u32 {
        return Err(DumpError::ImageFormatError(format!(
            "header size {} does not match runtime header size {HEADER_SIZE}",
            header.header_size
        )));
    }
    if header.file_len as usize != mmap.len() {
        return Err(DumpError::ImageFormatError(format!(
            "header file length {} does not match mapped length {}",
            header.file_len,
            mmap.len()
        )));
    }

    let expected_fingerprint = fingerprint_bytes();
    if header.fingerprint != expected_fingerprint {
        return Err(DumpError::FingerprintMismatch {
            expected: hex_string(&expected_fingerprint),
            found: hex_string(&header.fingerprint),
        });
    }

    // Baked stub bytes make ByteCodeFunction's repr(Rust) layout part of the
    // image contract, and the fingerprint alone cannot police it (unstamped
    // dev builds share a placeholder). A mismatch here is a clean reject —
    // the bootstrap cache regenerates; beside-binary images fail loudly
    // until fresh-build reruns (the pre-existing stale-image policy).
    let expected_witness = super::mapped_heap::stub_layout_witness();
    if header.stub_layout_witness != expected_witness {
        return Err(DumpError::ImageFormatError(format!(
            "stub layout witness {:#018x} does not match this binary's {:#018x} \
             (image dumped by a binary with a different ByteCodeFunction layout)",
            header.stub_layout_witness, expected_witness
        )));
    }

    // GNU pdumper validates the fixed header and build fingerprint on the
    // startup path; it does not hash the full mapped image before relocation.
    // Keep the checksum in the writer format for offline/debug validation, but
    // do not make normal pdump startup walk the entire file.

    let section_table_start = header.section_table_offset as usize;
    let section_table_len = header.section_table_len as usize;
    let section_table_end = checked_end(section_table_start, section_table_len, mmap.len())?;
    let expected_table_len = header.section_count as usize * SECTION_SIZE;
    if section_table_len != expected_table_len {
        return Err(DumpError::ImageFormatError(format!(
            "section table length {section_table_len} does not match section count {}",
            header.section_count
        )));
    }
    if section_table_start < HEADER_SIZE {
        return Err(DumpError::ImageFormatError(
            "section table overlaps header".to_string(),
        ));
    }
    if header.payload_offset < section_table_end as u64 {
        return Err(DumpError::ImageFormatError(
            "payload starts before section table ends".to_string(),
        ));
    }

    let mut sections = Vec::with_capacity(header.section_count as usize);
    for idx in 0..header.section_count as usize {
        let start = section_table_start + idx * SECTION_SIZE;
        let raw =
            *bytemuck::from_bytes::<DumpImageSection>(&mmap.bytes()[start..start + SECTION_SIZE]);
        DumpSectionKind::try_from(raw.kind)?;
        if raw.reserved != 0 {
            return Err(DumpError::ImageFormatError(format!(
                "section {idx} reserved field is nonzero"
            )));
        }
        if !raw.offset.is_multiple_of(SECTION_ALIGN) {
            return Err(DumpError::ImageFormatError(format!(
                "section {idx} offset {} is not {SECTION_ALIGN}-byte aligned",
                raw.offset
            )));
        }
        if raw.offset < header.payload_offset {
            return Err(DumpError::ImageFormatError(format!(
                "section {idx} starts before payload offset"
            )));
        }
        checked_end(raw.offset as usize, raw.len as usize, mmap.len())?;
        sections.push(raw);
    }

    let mut ranges: Vec<_> = sections
        .iter()
        .map(|section| {
            (
                section.offset,
                section.offset.saturating_add(section.len),
                section.kind,
            )
        })
        .collect();
    ranges.sort_unstable_by_key(|range| range.0);
    for pair in ranges.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err(DumpError::ImageFormatError(format!(
                "sections {} and {} overlap",
                pair[0].2, pair[1].2
            )));
        }
    }

    if std::env::var_os("NEOVM_PDUMP_STATS").is_some() {
        // One line per section so measurement sessions stop reverse-
        // engineering the byte budget from hexdumps (the fault-diet campaign
        // did exactly that). stderr keeps --batch stdout clean.
        eprintln!(
            "NEOVM_PDUMP_STATS: file {} bytes, planned_base {:#x}, mapped_at_planned_base {}",
            mmap.len(),
            header.planned_base,
            fixed_at_planned_base,
        );
        for section in &sections {
            eprintln!(
                "NEOVM_PDUMP_STATS: section kind={} offset {} len {}",
                section.kind, section.offset, section.len,
            );
        }
    }
    Ok(LoadedMmapImage {
        mmap,
        sections,
        fixed_at_planned_base,
        planned_base: header.planned_base,
    })
}

fn checked_end(start: usize, len: usize, file_len: usize) -> Result<usize, DumpError> {
    let end = start
        .checked_add(len)
        .ok_or_else(|| DumpError::ImageFormatError("pdump image offset overflow".into()))?;
    if end > file_len {
        return Err(DumpError::ImageFormatError(format!(
            "section range {start}..{end} exceeds image length {file_len}"
        )));
    }
    Ok(end)
}

fn align_up(value: u64, align: u64) -> u64 {
    debug_assert!(align.is_power_of_two());
    (value + align - 1) & !(align - 1)
}

fn checksum_body(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(&bytes[HEADER_SIZE..]);
    hasher.finalize().into()
}

#[cfg(test)]
#[path = "mmap_image/tests/mmap_image_test.rs"]
mod tests;

#[cfg(test)]
#[path = "mmap_image/tests/enum_decode_test.rs"]
mod enum_decode_tests;
