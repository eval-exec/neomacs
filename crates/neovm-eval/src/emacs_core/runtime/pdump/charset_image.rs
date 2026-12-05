//! Fixed-layout pdump section for charset registry state.
//!
//! Charset data is runtime-global table state in GNU Emacs.  This section
//! moves Neomacs' dump mirror out of RuntimeState bincode and into explicit
//! tables with stable method tags.
//!
//! Section version 7 carries GNU's two independent 256-entry Mule decode
//! tables. The charset identity and byte-width slots preserve definition
//! history, including slots that a later redefinition no longer names.
//! This is a hard cutover with whole pdump format 62: older dumps must be
//! regenerated with `cargo xtask fresh-build --profile release-fast`.

use bytemuck::{Pod, Zeroable};

use super::DumpError;
use super::object_value_codec::{Cursor, write_bool, write_u8, write_u32, write_u64, write_value};
#[doc(hidden)]
pub(crate) use super::types::{
    DumpCharsetInfo, DumpCharsetMethod, DumpCharsetRegistry, DumpCharsetSubsetSpec, DumpSymId,
    DumpValue,
};

const CHARSET_MAGIC: [u8; 16] = *b"NEOCHARSET\0\0\0\0\0\0";
const CHARSET_FORMAT_VERSION: u32 = 7;
const MULE_TABLE_LEN: usize = 256;
const ABSENT_EMACS_MULE_ORDER: u64 = u64::MAX;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct CharsetHeader {
    magic: [u8; 16],
    version: u32,
    header_size: u32,
    charset_count: u64,
    priority_sym_count: u64,
    priority_string_count: u64,
    next_id: i64,
    payload_offset: u64,
    payload_len: u64,
}

const HEADER_SIZE: usize = std::mem::size_of::<CharsetHeader>();

pub(crate) fn charset_section_bytes(registry: &DumpCharsetRegistry) -> Result<Vec<u8>, DumpError> {
    let mut bytes = vec![0; HEADER_SIZE];

    for charset in &registry.charsets {
        write_charset_info(&mut bytes, charset)?;
    }
    for sym in &registry.priority_syms {
        write_u32(&mut bytes, sym.0);
    }
    for name in &registry.priority {
        write_string(&mut bytes, name)?;
    }
    write_optional_symbols(
        &mut bytes,
        &registry.emacs_mule_order_syms,
        "emacs-mule order symbols",
    )?;
    write_optional_symbols(
        &mut bytes,
        &registry.priority_identity_syms,
        "charset identity symbols",
    )?;
    match &registry.alias_syms {
        Some(aliases) => {
            write_len(&mut bytes, aliases.len(), "charset alias pairs")?;
            for (alias, target) in aliases {
                write_u32(&mut bytes, alias.0);
                write_u32(&mut bytes, target.0);
            }
        }
        None => write_u64(&mut bytes, ABSENT_EMACS_MULE_ORDER),
    }
    match &registry.iso_designation_syms {
        Some(entries) => {
            write_len(&mut bytes, entries.len(), "charset ISO designations")?;
            for ((dimension, chars96, final_char), name) in entries {
                write_u64(&mut bytes, *dimension as u64);
                write_bool(&mut bytes, *chars96);
                write_u64(&mut bytes, *final_char as u64);
                write_u32(&mut bytes, name.0);
            }
        }
        None => write_u64(&mut bytes, ABSENT_EMACS_MULE_ORDER),
    }
    write_optional_sym_pairs(
        &mut bytes,
        &registry.published_names,
        "charset published names",
    )?;
    write_optional_bindings(&mut bytes, &registry.binding_slots)?;
    write_optional_plist_slots(&mut bytes, &registry.plist_slots)?;
    write_optional_symbols(
        &mut bytes,
        &registry.iso2022_members,
        "charset iso-2022 members",
    )?;
    write_optional_plist_lisp(&mut bytes, &registry.plist_lisp)?;
    write_mule_tables(&mut bytes, &registry.emacs_mule_tables)?;

    let payload_len = bytes.len() - HEADER_SIZE;
    let header = CharsetHeader {
        magic: CHARSET_MAGIC,
        version: CHARSET_FORMAT_VERSION,
        header_size: HEADER_SIZE as u32,
        charset_count: count_u64(registry.charsets.len(), "charset count")?,
        priority_sym_count: count_u64(registry.priority_syms.len(), "charset priority symbols")?,
        priority_string_count: count_u64(registry.priority.len(), "charset priority strings")?,
        next_id: registry.next_id,
        payload_offset: HEADER_SIZE as u64,
        payload_len: payload_len as u64,
    };
    bytes[..HEADER_SIZE].copy_from_slice(bytemuck::bytes_of(&header));
    Ok(bytes)
}

pub(crate) fn load_charset_section(section: &[u8]) -> Result<DumpCharsetRegistry, DumpError> {
    let header = read_header(section)?;
    let payload_offset = usize::try_from(header.payload_offset).map_err(|_| {
        DumpError::ImageFormatError("charset payload offset overflows usize".into())
    })?;
    let payload_len = usize::try_from(header.payload_len).map_err(|_| {
        DumpError::ImageFormatError("charset payload length overflows usize".into())
    })?;
    let end = payload_offset
        .checked_add(payload_len)
        .ok_or_else(|| DumpError::ImageFormatError("charset payload range overflows".into()))?;
    if payload_offset < HEADER_SIZE || end > section.len() {
        return Err(DumpError::ImageFormatError(
            "charset payload range is outside section".into(),
        ));
    }

    let mut cursor = Cursor::new(&section[payload_offset..end]);
    let mut charsets = Vec::with_capacity(to_usize(header.charset_count, "charset count")?);
    for _ in 0..header.charset_count {
        charsets.push(read_charset_info(&mut cursor)?);
    }
    let mut priority_syms = Vec::with_capacity(to_usize(
        header.priority_sym_count,
        "charset priority symbols",
    )?);
    for _ in 0..header.priority_sym_count {
        priority_syms.push(DumpSymId(cursor.read_u32("charset priority symbol")?));
    }
    let mut priority = Vec::with_capacity(to_usize(
        header.priority_string_count,
        "charset priority strings",
    )?);
    for _ in 0..header.priority_string_count {
        priority.push(read_string(&mut cursor)?);
    }
    let emacs_mule_order_syms = read_optional_symbols(&mut cursor, "emacs-mule order symbols")?;
    let priority_identity_syms = read_optional_symbols(&mut cursor, "charset identity symbols")?;
    let count = cursor.read_u64("charset alias pair count")?;
    let alias_syms = if count == ABSENT_EMACS_MULE_ORDER {
        None
    } else {
        let count = to_usize(count, "charset alias pair count")?;
        if count > cursor.remaining() / (2 * std::mem::size_of::<u32>()) {
            return Err(DumpError::ImageFormatError(
                "charset alias pairs exceed payload".into(),
            ));
        }
        let mut pairs = Vec::with_capacity(count);
        for _ in 0..count {
            pairs.push((
                DumpSymId(cursor.read_u32("charset alias")?),
                DumpSymId(cursor.read_u32("charset alias target")?),
            ));
        }
        Some(pairs)
    };
    let count = cursor.read_u64("charset ISO designation count")?;
    let iso_designation_syms = if count == ABSENT_EMACS_MULE_ORDER {
        None
    } else {
        let count = to_usize(count, "charset ISO designation count")?;
        // dimension (8) + chars96 (1) + final char (8) + symbol (4).
        if count > cursor.remaining() / 21 {
            return Err(DumpError::ImageFormatError(
                "charset ISO designations exceed payload".into(),
            ));
        }
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let dimension = cursor.read_i64("charset ISO dimension")?;
            let chars96 = cursor.read_bool("charset ISO chars-96 flag")?;
            let final_char = cursor.read_i64("charset ISO final char")?;
            let name = DumpSymId(cursor.read_u32("charset ISO designation name")?);
            entries.push(((dimension, chars96, final_char), name));
        }
        Some(entries)
    };
    let published_names = read_optional_sym_pairs(&mut cursor, "charset published names")?;
    let binding_slots = read_optional_bindings(&mut cursor)?;
    let plist_slots = read_optional_plist_slots(&mut cursor)?;
    let iso2022_members = read_optional_symbols(&mut cursor, "charset iso-2022 members")?;
    let plist_lisp = read_optional_plist_lisp(&mut cursor)?;
    let emacs_mule_tables = read_mule_tables(&mut cursor)?;

    if !cursor.is_empty() {
        return Err(DumpError::ImageFormatError(format!(
            "charset section has {} trailing payload bytes",
            cursor.remaining()
        )));
    }

    Ok(DumpCharsetRegistry {
        charsets,
        priority_syms,
        priority,
        emacs_mule_order_syms,
        emacs_mule_tables,
        priority_identity_syms,
        alias_syms,
        iso_designation_syms,
        published_names,
        binding_slots,
        plist_slots,
        iso2022_members,
        plist_lisp,
        next_id: header.next_id,
    })
}

/// Fixed-size source tables: each slot keeps its historical physical
/// charset identity and byte width, including widths in unmapped slots.
fn write_mule_tables(
    out: &mut Vec<u8>,
    (names, widths): &(Vec<Option<DumpSymId>>, Vec<u8>),
) -> Result<(), DumpError> {
    if names.len() != MULE_TABLE_LEN || widths.len() != MULE_TABLE_LEN {
        return Err(DumpError::SerializationError(
            "Mule tables must each contain 256 entries".into(),
        ));
    }
    write_u64(out, MULE_TABLE_LEN as u64);
    for (name, width) in names.iter().zip(widths) {
        write_bool(out, name.is_some());
        if let Some(name) = name {
            write_u32(out, name.0);
        }
        write_u8(out, *width);
    }
    Ok(())
}

fn read_mule_tables(
    cursor: &mut Cursor<'_>,
) -> Result<(Vec<Option<DumpSymId>>, Vec<u8>), DumpError> {
    if cursor.read_u64("Mule table length")? != MULE_TABLE_LEN as u64 {
        return Err(DumpError::ImageFormatError(
            "Mule tables must each contain 256 entries".into(),
        ));
    }
    // Every slot has at least the presence flag and width byte. Check before
    // allocating; mapped slots additionally require a symbol id.
    if cursor.remaining() < 2 * MULE_TABLE_LEN {
        return Err(DumpError::ImageFormatError(
            "Mule tables exceed charset payload".into(),
        ));
    }
    let mut names = Vec::with_capacity(MULE_TABLE_LEN);
    let mut widths = Vec::with_capacity(MULE_TABLE_LEN);
    for _ in 0..MULE_TABLE_LEN {
        let name = if cursor.read_bool("Mule charset present")? {
            Some(DumpSymId(cursor.read_u32("Mule charset identity")?))
        } else {
            None
        };
        names.push(name);
        widths.push(cursor.read_u8("Mule byte width")?);
    }
    Ok((names, widths))
}

fn write_optional_symbols(
    out: &mut Vec<u8>,
    names: &Option<Vec<DumpSymId>>,
    what: &str,
) -> Result<(), DumpError> {
    match names {
        Some(names) => {
            write_len(out, names.len(), what)?;
            for name in names {
                write_u32(out, name.0);
            }
        }
        None => write_u64(out, ABSENT_EMACS_MULE_ORDER),
    }
    Ok(())
}

fn read_optional_symbols(
    cursor: &mut Cursor<'_>,
    what: &str,
) -> Result<Option<Vec<DumpSymId>>, DumpError> {
    let count = cursor.read_u64(what)?;
    if count == ABSENT_EMACS_MULE_ORDER {
        return Ok(None);
    }
    let count = to_usize(count, what)?;
    if count > cursor.remaining() / std::mem::size_of::<u32>() {
        return Err(DumpError::ImageFormatError(format!(
            "{what} exceed charset payload"
        )));
    }
    let mut names = Vec::with_capacity(count);
    for _ in 0..count {
        names.push(DumpSymId(cursor.read_u32(what)?));
    }
    Ok(Some(names))
}

fn write_optional_sym_pairs(
    out: &mut Vec<u8>,
    pairs: &Option<Vec<(DumpSymId, DumpSymId)>>,
    what: &str,
) -> Result<(), DumpError> {
    match pairs {
        Some(pairs) => {
            write_len(out, pairs.len(), what)?;
            for (left, right) in pairs {
                write_u32(out, left.0);
                write_u32(out, right.0);
            }
        }
        None => write_u64(out, ABSENT_EMACS_MULE_ORDER),
    }
    Ok(())
}

fn read_optional_sym_pairs(
    cursor: &mut Cursor<'_>,
    what: &str,
) -> Result<Option<Vec<(DumpSymId, DumpSymId)>>, DumpError> {
    let count = cursor.read_u64(what)?;
    if count == ABSENT_EMACS_MULE_ORDER {
        return Ok(None);
    }
    let count = to_usize(count, what)?;
    if count > cursor.remaining() / (2 * std::mem::size_of::<u32>()) {
        return Err(DumpError::ImageFormatError(format!(
            "{what} exceed charset payload"
        )));
    }
    let mut pairs = Vec::with_capacity(count);
    for _ in 0..count {
        pairs.push((
            DumpSymId(cursor.read_u32(what)?),
            DumpSymId(cursor.read_u32(what)?),
        ));
    }
    Ok(Some(pairs))
}

fn write_optional_bindings(
    out: &mut Vec<u8>,
    records: &Option<Vec<(DumpSymId, DumpSymId, u32)>>,
) -> Result<(), DumpError> {
    match records {
        Some(records) => {
            write_len(out, records.len(), "charset binding slots")?;
            for (name, identity, slot) in records {
                write_u32(out, name.0);
                write_u32(out, identity.0);
                write_u32(out, *slot);
            }
        }
        None => write_u64(out, ABSENT_EMACS_MULE_ORDER),
    }
    Ok(())
}

fn read_optional_bindings(
    cursor: &mut Cursor<'_>,
) -> Result<Option<Vec<(DumpSymId, DumpSymId, u32)>>, DumpError> {
    let count = cursor.read_u64("charset binding slots")?;
    if count == ABSENT_EMACS_MULE_ORDER {
        return Ok(None);
    }
    let count = to_usize(count, "charset binding slots")?;
    if count > cursor.remaining() / (3 * std::mem::size_of::<u32>()) {
        return Err(DumpError::ImageFormatError(
            "charset binding slots exceed payload".into(),
        ));
    }
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        records.push((
            DumpSymId(cursor.read_u32("charset binding name")?),
            DumpSymId(cursor.read_u32("charset binding identity")?),
            cursor.read_u32("charset binding slot")?,
        ));
    }
    Ok(Some(records))
}

fn write_optional_plist_slots(
    out: &mut Vec<u8>,
    slots: &Option<Vec<Option<Vec<(DumpSymId, DumpValue)>>>>,
) -> Result<(), DumpError> {
    match slots {
        Some(slots) => {
            write_len(out, slots.len(), "charset plist slots")?;
            for slot in slots {
                match slot {
                    Some(pairs) => {
                        write_u8(out, 1);
                        write_sym_value_pairs(out, pairs)?;
                    }
                    None => write_u8(out, 0),
                }
            }
        }
        None => write_u64(out, ABSENT_EMACS_MULE_ORDER),
    }
    Ok(())
}

fn write_optional_plist_lisp(
    out: &mut Vec<u8>,
    slots: &Option<Vec<Option<DumpValue>>>,
) -> Result<(), DumpError> {
    match slots {
        Some(slots) => {
            write_len(out, slots.len(), "charset plist lisp")?;
            for slot in slots {
                match slot {
                    Some(value) => {
                        write_u8(out, 1);
                        write_value(out, value)?;
                    }
                    None => write_u8(out, 0),
                }
            }
        }
        None => write_u64(out, ABSENT_EMACS_MULE_ORDER),
    }
    Ok(())
}

fn read_optional_plist_lisp(
    cursor: &mut Cursor<'_>,
) -> Result<Option<Vec<Option<DumpValue>>>, DumpError> {
    let count = cursor.read_u64("charset plist lisp")?;
    if count == ABSENT_EMACS_MULE_ORDER {
        return Ok(None);
    }
    let count = to_usize(count, "charset plist lisp")?;
    if count > cursor.remaining() {
        return Err(DumpError::ImageFormatError(
            "charset plist lisp exceeds payload".into(),
        ));
    }
    let mut slots = Vec::with_capacity(count);
    for _ in 0..count {
        match cursor.read_u8("charset plist lisp tag")? {
            0 => slots.push(None),
            1 => slots.push(Some(cursor.read_value()?)),
            other => {
                return Err(DumpError::ImageFormatError(format!(
                    "unknown charset plist lisp tag {other}"
                )));
            }
        }
    }
    Ok(Some(slots))
}

fn read_optional_plist_slots(
    cursor: &mut Cursor<'_>,
) -> Result<Option<Vec<Option<Vec<(DumpSymId, DumpValue)>>>>, DumpError> {
    let count = cursor.read_u64("charset plist slots")?;
    if count == ABSENT_EMACS_MULE_ORDER {
        return Ok(None);
    }
    let count = to_usize(count, "charset plist slots")?;
    if count > cursor.remaining() {
        return Err(DumpError::ImageFormatError(
            "charset plist slots exceed payload".into(),
        ));
    }
    let mut slots = Vec::with_capacity(count);
    for _ in 0..count {
        match cursor.read_u8("charset plist slot tag")? {
            0 => slots.push(None),
            1 => slots.push(Some(read_sym_value_pairs(cursor)?)),
            other => {
                return Err(DumpError::ImageFormatError(format!(
                    "unknown charset plist slot tag {other}"
                )));
            }
        }
    }
    Ok(Some(slots))
}

fn read_header(section: &[u8]) -> Result<CharsetHeader, DumpError> {
    if section.len() < HEADER_SIZE {
        return Err(DumpError::ImageFormatError(format!(
            "charset section shorter than header: {} < {HEADER_SIZE}",
            section.len()
        )));
    }
    let header = *bytemuck::from_bytes::<CharsetHeader>(&section[..HEADER_SIZE]);
    if header.magic != CHARSET_MAGIC {
        return Err(DumpError::ImageFormatError(
            "charset section has bad magic".into(),
        ));
    }
    if header.version != CHARSET_FORMAT_VERSION {
        return Err(DumpError::UnsupportedVersion(header.version));
    }
    if header.header_size != HEADER_SIZE as u32 {
        return Err(DumpError::ImageFormatError(format!(
            "charset header size {} does not match runtime header size {HEADER_SIZE}",
            header.header_size
        )));
    }
    Ok(header)
}

fn write_charset_info(out: &mut Vec<u8>, info: &DumpCharsetInfo) -> Result<(), DumpError> {
    write_i64(out, info.id);
    write_opt_sym(out, info.name_sym);
    write_opt_string(out, info.name.as_deref())?;
    write_i64(out, info.dimension);
    for value in info.code_space {
        write_i64(out, value);
    }
    write_i64(out, info.min_code);
    write_i64(out, info.max_code);
    write_opt_i64(out, info.iso_final_char);
    write_opt_i64(out, info.iso_revision);
    write_opt_i64(out, info.emacs_mule_id);
    write_bool(out, info.ascii_compatible_p);
    write_bool(out, info.supplementary_p);
    write_bool(out, info.unified_p);
    write_opt_i64(out, info.invalid_code);
    write_value(out, &info.unify_map)?;
    write_charset_method(out, &info.method)?;
    write_sym_value_pairs(out, &info.plist_syms)?;
    write_string_value_pairs(out, &info.plist)?;
    Ok(())
}

fn read_charset_info(cursor: &mut Cursor<'_>) -> Result<DumpCharsetInfo, DumpError> {
    let mut code_space = [0; 8];
    Ok(DumpCharsetInfo {
        id: read_i64(cursor, "charset id")?,
        name_sym: read_opt_sym(cursor)?,
        name: read_opt_string(cursor)?,
        dimension: read_i64(cursor, "charset dimension")?,
        code_space: {
            for value in &mut code_space {
                *value = read_i64(cursor, "charset code-space entry")?;
            }
            code_space
        },
        min_code: read_i64(cursor, "charset min-code")?,
        max_code: read_i64(cursor, "charset max-code")?,
        iso_final_char: read_opt_i64(cursor, "charset iso-final-char")?,
        iso_revision: read_opt_i64(cursor, "charset iso-revision")?,
        emacs_mule_id: read_opt_i64(cursor, "charset emacs-mule-id")?,
        ascii_compatible_p: cursor.read_bool("charset ascii-compatible")?,
        supplementary_p: cursor.read_bool("charset supplementary")?,
        unified_p: cursor.read_bool("charset unified")?,
        invalid_code: read_opt_i64(cursor, "charset invalid-code")?,
        unify_map: cursor.read_value()?,
        method: read_charset_method(cursor)?,
        plist_syms: read_sym_value_pairs(cursor)?,
        plist: read_string_value_pairs(cursor)?,
    })
}

const METHOD_OFFSET: u8 = 0;
const METHOD_MAP: u8 = 1;
const METHOD_SUBSET: u8 = 2;
const METHOD_SUPERSET_SYMS: u8 = 3;
const METHOD_SUPERSET_STRINGS: u8 = 4;

fn write_charset_method(out: &mut Vec<u8>, method: &DumpCharsetMethod) -> Result<(), DumpError> {
    match method {
        DumpCharsetMethod::Offset(offset) => {
            write_u8(out, METHOD_OFFSET);
            write_i64(out, *offset);
        }
        DumpCharsetMethod::Map(name) => {
            write_u8(out, METHOD_MAP);
            write_string(out, name)?;
        }
        DumpCharsetMethod::Subset(spec) => {
            write_u8(out, METHOD_SUBSET);
            write_subset_spec(out, spec)?;
        }
        DumpCharsetMethod::SupersetSyms(entries) => {
            write_u8(out, METHOD_SUPERSET_SYMS);
            write_sym_i64_pairs(out, entries)?;
        }
        DumpCharsetMethod::Superset(entries) => {
            write_u8(out, METHOD_SUPERSET_STRINGS);
            write_string_i64_pairs(out, entries)?;
        }
    }
    Ok(())
}

fn read_charset_method(cursor: &mut Cursor<'_>) -> Result<DumpCharsetMethod, DumpError> {
    match cursor.read_u8("charset method tag")? {
        METHOD_OFFSET => Ok(DumpCharsetMethod::Offset(read_i64(
            cursor,
            "charset offset method",
        )?)),
        METHOD_MAP => Ok(DumpCharsetMethod::Map(read_string(cursor)?)),
        METHOD_SUBSET => Ok(DumpCharsetMethod::Subset(read_subset_spec(cursor)?)),
        METHOD_SUPERSET_SYMS => Ok(DumpCharsetMethod::SupersetSyms(read_sym_i64_pairs(cursor)?)),
        METHOD_SUPERSET_STRINGS => Ok(DumpCharsetMethod::Superset(read_string_i64_pairs(cursor)?)),
        other => Err(DumpError::ImageFormatError(format!(
            "unknown charset method tag {other}"
        ))),
    }
}

fn write_subset_spec(out: &mut Vec<u8>, spec: &DumpCharsetSubsetSpec) -> Result<(), DumpError> {
    write_opt_sym(out, spec.parent_sym);
    write_opt_string(out, spec.parent.as_deref())?;
    write_i64(out, spec.parent_min_code);
    write_i64(out, spec.parent_max_code);
    write_i64(out, spec.offset);
    Ok(())
}

fn read_subset_spec(cursor: &mut Cursor<'_>) -> Result<DumpCharsetSubsetSpec, DumpError> {
    Ok(DumpCharsetSubsetSpec {
        parent_sym: read_opt_sym(cursor)?,
        parent: read_opt_string(cursor)?,
        parent_min_code: read_i64(cursor, "charset subset min code")?,
        parent_max_code: read_i64(cursor, "charset subset max code")?,
        offset: read_i64(cursor, "charset subset offset")?,
    })
}

fn write_sym_value_pairs(
    out: &mut Vec<u8>,
    pairs: &[(DumpSymId, DumpValue)],
) -> Result<(), DumpError> {
    write_len(out, pairs.len(), "symbol/value pair count")?;
    for (sym, value) in pairs {
        write_u32(out, sym.0);
        write_value(out, value)?;
    }
    Ok(())
}

fn read_sym_value_pairs(cursor: &mut Cursor<'_>) -> Result<Vec<(DumpSymId, DumpValue)>, DumpError> {
    let len = read_len(cursor, "symbol/value pair count")?;
    let mut pairs = Vec::with_capacity(len);
    for _ in 0..len {
        pairs.push((
            DumpSymId(cursor.read_u32("symbol/value symbol")?),
            cursor.read_value()?,
        ));
    }
    Ok(pairs)
}

fn write_string_value_pairs(
    out: &mut Vec<u8>,
    pairs: &[(String, DumpValue)],
) -> Result<(), DumpError> {
    write_len(out, pairs.len(), "string/value pair count")?;
    for (key, value) in pairs {
        write_string(out, key)?;
        write_value(out, value)?;
    }
    Ok(())
}

fn read_string_value_pairs(cursor: &mut Cursor<'_>) -> Result<Vec<(String, DumpValue)>, DumpError> {
    let len = read_len(cursor, "string/value pair count")?;
    let mut pairs = Vec::with_capacity(len);
    for _ in 0..len {
        pairs.push((read_string(cursor)?, cursor.read_value()?));
    }
    Ok(pairs)
}

fn write_sym_i64_pairs(out: &mut Vec<u8>, pairs: &[(DumpSymId, i64)]) -> Result<(), DumpError> {
    write_len(out, pairs.len(), "symbol/i64 pair count")?;
    for (sym, value) in pairs {
        write_u32(out, sym.0);
        write_i64(out, *value);
    }
    Ok(())
}

fn read_sym_i64_pairs(cursor: &mut Cursor<'_>) -> Result<Vec<(DumpSymId, i64)>, DumpError> {
    let len = read_len(cursor, "symbol/i64 pair count")?;
    let mut pairs = Vec::with_capacity(len);
    for _ in 0..len {
        pairs.push((
            DumpSymId(cursor.read_u32("symbol/i64 symbol")?),
            read_i64(cursor, "symbol/i64 value")?,
        ));
    }
    Ok(pairs)
}

fn write_string_i64_pairs(out: &mut Vec<u8>, pairs: &[(String, i64)]) -> Result<(), DumpError> {
    write_len(out, pairs.len(), "string/i64 pair count")?;
    for (key, value) in pairs {
        write_string(out, key)?;
        write_i64(out, *value);
    }
    Ok(())
}

fn read_string_i64_pairs(cursor: &mut Cursor<'_>) -> Result<Vec<(String, i64)>, DumpError> {
    let len = read_len(cursor, "string/i64 pair count")?;
    let mut pairs = Vec::with_capacity(len);
    for _ in 0..len {
        pairs.push((read_string(cursor)?, read_i64(cursor, "string/i64 value")?));
    }
    Ok(pairs)
}

fn write_opt_sym(out: &mut Vec<u8>, sym: Option<DumpSymId>) {
    match sym {
        Some(sym) => {
            write_bool(out, true);
            write_u32(out, sym.0);
        }
        None => write_bool(out, false),
    }
}

fn read_opt_sym(cursor: &mut Cursor<'_>) -> Result<Option<DumpSymId>, DumpError> {
    if cursor.read_bool("optional symbol present")? {
        Ok(Some(DumpSymId(cursor.read_u32("optional symbol")?)))
    } else {
        Ok(None)
    }
}

fn write_opt_string(out: &mut Vec<u8>, value: Option<&str>) -> Result<(), DumpError> {
    match value {
        Some(value) => {
            write_bool(out, true);
            write_string(out, value)?;
        }
        None => write_bool(out, false),
    }
    Ok(())
}

fn read_opt_string(cursor: &mut Cursor<'_>) -> Result<Option<String>, DumpError> {
    if cursor.read_bool("optional string present")? {
        Ok(Some(read_string(cursor)?))
    } else {
        Ok(None)
    }
}

fn write_opt_i64(out: &mut Vec<u8>, value: Option<i64>) {
    match value {
        Some(value) => {
            write_bool(out, true);
            write_i64(out, value);
        }
        None => write_bool(out, false),
    }
}

fn read_opt_i64(cursor: &mut Cursor<'_>, what: &str) -> Result<Option<i64>, DumpError> {
    if cursor.read_bool("optional i64 present")? {
        Ok(Some(read_i64(cursor, what)?))
    } else {
        Ok(None)
    }
}

fn write_string(out: &mut Vec<u8>, value: &str) -> Result<(), DumpError> {
    write_len(out, value.len(), "string byte length")?;
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn read_string(cursor: &mut Cursor<'_>) -> Result<String, DumpError> {
    let len = read_len(cursor, "string byte length")?;
    let mut bytes = Vec::with_capacity(len);
    for _ in 0..len {
        bytes.push(cursor.read_u8("string byte")?);
    }
    String::from_utf8(bytes)
        .map_err(|err| DumpError::ImageFormatError(format!("invalid UTF-8 string: {err}")))
}

fn write_len(out: &mut Vec<u8>, len: usize, what: &str) -> Result<(), DumpError> {
    write_u64(out, count_u64(len, what)?);
    Ok(())
}

fn read_len(cursor: &mut Cursor<'_>, what: &str) -> Result<usize, DumpError> {
    to_usize(cursor.read_u64(what)?, what)
}

fn write_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_ne_bytes());
}

fn read_i64(cursor: &mut Cursor<'_>, what: &str) -> Result<i64, DumpError> {
    Ok(i64::from_ne_bytes(cursor.read_u64(what)?.to_ne_bytes()))
}

fn count_u64(count: usize, what: &str) -> Result<u64, DumpError> {
    u64::try_from(count).map_err(|_| DumpError::SerializationError(format!("{what} overflows u64")))
}

fn to_usize(count: u64, what: &str) -> Result<usize, DumpError> {
    usize::try_from(count)
        .map_err(|_| DumpError::ImageFormatError(format!("{what} overflows usize")))
}

pub(crate) fn empty_charset_registry() -> DumpCharsetRegistry {
    DumpCharsetRegistry {
        charsets: Vec::new(),
        priority_syms: Vec::new(),
        priority: Vec::new(),
        emacs_mule_order_syms: None,
        emacs_mule_tables: (
            vec![None; MULE_TABLE_LEN],
            (0..MULE_TABLE_LEN)
                .map(|index| match index {
                    0x9A | 0x9B => 3,
                    0x9C | 0x9D => 4,
                    _ => 1,
                })
                .collect(),
        ),
        priority_identity_syms: None,
        alias_syms: None,
        iso_designation_syms: None,
        published_names: None,
        binding_slots: None,
        plist_slots: None,
        iso2022_members: None,
        plist_lisp: None,
        next_id: 0,
    }
}

#[cfg(test)]
#[path = "charset_image/tests/charset_image_test.rs"]
mod tests;

#[cfg(test)]
#[path = "charset_image/tests/mule_order_test.rs"]
mod mule_order_tests;
