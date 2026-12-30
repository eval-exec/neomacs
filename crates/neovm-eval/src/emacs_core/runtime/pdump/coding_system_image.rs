//! Coding registry graph image, version 5.
//!
//! Attributes, specs and public bindings have independent identities. Alias
//! lists use the ordinary DumpValue codec so the surrounding dump's single
//! object graph preserves sharing with Lisp-held references. Version 5 admits
//! the full Emacs character domain for mnemonics; version 4 admitted only Rust
//! Unicode scalars. Version 3 also lacked an attrs-owned public plist head.
//! Earlier sections are rejected and must be rebuilt.

use std::collections::HashSet;

use bytemuck::{Pod, Zeroable};

use super::DumpError;
use super::object_value_codec::{Cursor, write_bool, write_u8, write_u32, write_u64, write_value};
#[doc(hidden)]
pub(crate) use super::types::{
    DumpAliasList, DumpBootstrapCodecRecipe, DumpCodecBom, DumpCodecEndian, DumpCodingAttrs,
    DumpCodingSpec, DumpCodingSystemManager, DumpFixedEol, DumpRegisteredEol, DumpSingleByteCodec,
    DumpSymId, DumpValue,
};

const CODING_MAGIC: [u8; 16] = *b"NEOCODING\0\0\0\0\0\0\0";
const CODING_FORMAT_VERSION: u32 = 5;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct CodingHeader {
    magic: [u8; 16],
    version: u32,
    header_size: u32,
    attrs_count: u64,
    spec_count: u64,
    binding_count: u64,
    definition_order_count: u64,
    priority_count: u64,
    payload_offset: u64,
    payload_len: u64,
}

const HEADER_SIZE: usize = std::mem::size_of::<CodingHeader>();

pub(crate) fn coding_system_section_bytes(
    manager: &DumpCodingSystemManager,
) -> Result<Vec<u8>, DumpError> {
    validate_coding_system_manager_graph(manager)?;
    let mut bytes = vec![0; HEADER_SIZE];
    for attrs in &manager.attrs {
        write_attrs(&mut bytes, attrs)?;
    }
    for spec in &manager.specs {
        validate_alias_list(&spec.aliases)?;
        write_u32(&mut bytes, spec.attrs);
        write_registered_eol(&mut bytes, &spec.eol);
        match &spec.aliases {
            DumpAliasList::Pending(names) => {
                write_u8(&mut bytes, 0);
                write_sym_vec(&mut bytes, names)?;
            }
            DumpAliasList::Materialized(value) => {
                write_u8(&mut bytes, 1);
                write_value(&mut bytes, value)?;
            }
        }
    }
    for (name, spec) in &manager.bindings {
        write_u32(&mut bytes, name.0);
        write_u32(&mut bytes, *spec);
    }
    for names in [&manager.definition_order_syms, &manager.priority_syms] {
        for name in names {
            write_u32(&mut bytes, name.0);
        }
    }
    for name in [
        manager.keyboard_coding_sym,
        manager.terminal_coding_sym,
        manager.sjis_coding_sym,
        manager.big5_coding_sym,
    ] {
        write_opt_sym(&mut bytes, name);
    }
    let header = CodingHeader {
        magic: CODING_MAGIC,
        version: CODING_FORMAT_VERSION,
        header_size: HEADER_SIZE as u32,
        attrs_count: count_u64(manager.attrs.len(), "coding attrs count")?,
        spec_count: count_u64(manager.specs.len(), "coding spec count")?,
        binding_count: count_u64(manager.bindings.len(), "coding binding count")?,
        definition_order_count: count_u64(
            manager.definition_order_syms.len(),
            "definition order count",
        )?,
        priority_count: count_u64(manager.priority_syms.len(), "coding priority count")?,
        payload_offset: HEADER_SIZE as u64,
        payload_len: count_u64(bytes.len() - HEADER_SIZE, "coding payload length")?,
    };
    bytes[..HEADER_SIZE].copy_from_slice(bytemuck::bytes_of(&header));
    Ok(bytes)
}

pub(crate) fn load_coding_system_section(
    section: &[u8],
) -> Result<DumpCodingSystemManager, DumpError> {
    let header = read_header(section)?;
    let payload_len = to_usize(header.payload_len, "coding payload length")?;
    if header.payload_offset != HEADER_SIZE as u64
        || HEADER_SIZE.checked_add(payload_len) != Some(section.len())
    {
        return Err(format_error(
            "coding payload range does not exactly match section",
        ));
    }
    // Check all declared table counts against their minimum byte footprints
    // before reserving or looping. Nested vectors have the same bounded rule.
    let mut minimum = 4usize; // Four optional-symbol presence bytes.
    for (count, stride, what) in [
        (header.attrs_count, 42usize, "coding attrs count"),
        (header.spec_count, 8, "coding spec count"),
        (header.binding_count, 8, "coding binding count"),
        (header.definition_order_count, 4, "definition order count"),
        (header.priority_count, 4, "coding priority count"),
    ] {
        minimum = to_usize(count, what)?
            .checked_mul(stride)
            .and_then(|bytes| minimum.checked_add(bytes))
            .ok_or_else(|| format_error("coding table byte count overflows"))?;
    }
    if minimum > payload_len
        || header.attrs_count > u32::MAX as u64
        || header.spec_count > u32::MAX as u64
    {
        return Err(format_error(
            "coding table counts exceed payload or wire index range",
        ));
    }
    let mut cursor = Cursor::new(&section[HEADER_SIZE..]);
    let mut manager = empty_coding_system_manager();
    for _ in 0..header.attrs_count {
        manager.attrs.push(read_attrs(&mut cursor)?);
    }
    for _ in 0..header.spec_count {
        let attrs = cursor.read_u32("coding spec attrs index")?;
        let eol = read_registered_eol(&mut cursor)?;
        let aliases = match cursor.read_u8("coding alias-list tag")? {
            0 => DumpAliasList::Pending(read_sym_vec(&mut cursor)?),
            1 => DumpAliasList::Materialized(cursor.read_value()?),
            tag => return Err(invalid_tag("coding alias-list", tag)),
        };
        manager.specs.push(DumpCodingSpec {
            attrs,
            eol,
            aliases,
        });
    }
    for _ in 0..header.binding_count {
        manager.bindings.push((
            DumpSymId(cursor.read_u32("coding binding name")?),
            cursor.read_u32("coding binding spec index")?,
        ));
    }
    for _ in 0..header.definition_order_count {
        manager
            .definition_order_syms
            .push(DumpSymId(cursor.read_u32("coding definition name")?));
    }
    for _ in 0..header.priority_count {
        manager
            .priority_syms
            .push(DumpSymId(cursor.read_u32("coding priority name")?));
    }
    manager.keyboard_coding_sym = read_opt_sym(&mut cursor)?;
    manager.terminal_coding_sym = read_opt_sym(&mut cursor)?;
    manager.sjis_coding_sym = read_opt_sym(&mut cursor)?;
    manager.big5_coding_sym = read_opt_sym(&mut cursor)?;
    if !cursor.is_empty() {
        return Err(format_error(format!(
            "coding section has {} trailing payload bytes",
            cursor.remaining()
        )));
    }
    validate_coding_system_manager_graph(&manager)?;
    Ok(manager)
}

/// Cross-section symbol/object ID bounds belong to the surrounding loader;
/// this section has only the local attrs/spec tables available for validation.
pub(crate) fn validate_coding_system_manager_graph(
    manager: &DumpCodingSystemManager,
) -> Result<(), DumpError> {
    if manager.attrs.len() > u32::MAX as usize || manager.specs.len() > u32::MAX as usize {
        return Err(format_error("coding tables exceed wire index range"));
    }
    let mut bindings = HashSet::new();
    for (name, spec) in &manager.bindings {
        if *spec as usize >= manager.specs.len() {
            return Err(format_error(format!(
                "coding binding references missing spec {spec}"
            )));
        }
        if !bindings.insert(name.0) {
            return Err(format_error("duplicate coding binding name"));
        }
    }
    for spec in &manager.specs {
        validate_alias_list(&spec.aliases)?;
        if spec.attrs as usize >= manager.attrs.len() {
            return Err(format_error(format!(
                "coding spec references missing attrs {}",
                spec.attrs
            )));
        }
    }
    for attrs in &manager.attrs {
        validate_coding_mnemonic(attrs.mnemonic)?;
        let mut keys = HashSet::new();
        for (key, _) in &attrs.properties_syms {
            if !keys.insert(key.0) {
                return Err(format_error("duplicate coding attrs property key"));
            }
        }
        let mut keys = HashSet::new();
        for (key, _) in &attrs.int_properties {
            if !keys.insert(*key) {
                return Err(format_error("duplicate coding attrs integer property key"));
            }
        }
        if let Some(DumpBootstrapCodecRecipe::EncodingRs {
            canonical_label, ..
        }) = &attrs.bootstrap_recipe
        {
            validate_encoding_label(canonical_label)?;
        }
    }
    Ok(())
}

/// Check the section contract without restoring runtime state.
pub(crate) fn validate_section_header(section: &[u8]) -> Result<(), DumpError> {
    read_header(section).map(|_| ())
}

fn read_header(section: &[u8]) -> Result<CodingHeader, DumpError> {
    // Version is in the shared prefix. Reject v2 explicitly even if its header
    // size/layout differs; there is no lossy old-name-table importer.
    let mut prefix = Cursor::new(section);
    if prefix.read_exact(16, "coding magic")? != CODING_MAGIC.as_slice() {
        return Err(format_error("coding section has bad magic"));
    }
    let version = prefix.read_u32("coding version")?;
    if version != CODING_FORMAT_VERSION {
        return Err(DumpError::UnsupportedVersion(version));
    }
    let bytes = section
        .get(..HEADER_SIZE)
        .ok_or_else(|| format_error("coding section shorter than v5 header"))?;
    let header: CodingHeader = bytemuck::pod_read_unaligned(bytes);
    if header.header_size != HEADER_SIZE as u32 {
        return Err(format_error("coding header size does not match v5 layout"));
    }
    Ok(header)
}

fn validate_coding_mnemonic(code: u32) -> Result<(), DumpError> {
    if neovm_value::emacs_char::EmacsChar::from_code(code).is_none() {
        return Err(format_error(format!(
            "coding mnemonic {code} is outside Emacs character range",
        )));
    }
    Ok(())
}

fn write_attrs(out: &mut Vec<u8>, attrs: &DumpCodingAttrs) -> Result<(), DumpError> {
    write_u32(out, attrs.base_name_sym.0);
    write_u32(out, attrs.coding_type_sym.0);
    write_u32(out, attrs.mnemonic);
    write_bool(out, attrs.ascii_compatible_p);
    write_sym_vec(out, &attrs.charset_list_syms)?;
    write_opt_sym(out, attrs.post_read_conversion_sym);
    write_opt_sym(out, attrs.pre_write_conversion_sym);
    write_opt_char(out, attrs.default_char);
    write_bool(out, attrs.for_unibyte);
    write_len(out, attrs.properties_syms.len(), "coding property count")?;
    for (key, value) in &attrs.properties_syms {
        write_u32(out, key.0);
        write_value(out, value)?;
    }
    write_len(
        out,
        attrs.int_properties.len(),
        "coding integer property count",
    )?;
    for (key, value) in &attrs.int_properties {
        out.extend_from_slice(&key.to_ne_bytes());
        write_value(out, value)?;
    }
    write_recipe(out, attrs.bootstrap_recipe.as_ref())?;
    Ok(())
}

fn read_attrs(cursor: &mut Cursor<'_>) -> Result<DumpCodingAttrs, DumpError> {
    let base_name_sym = DumpSymId(cursor.read_u32("coding base name")?);
    let coding_type_sym = DumpSymId(cursor.read_u32("coding type")?);
    let mnemonic = cursor.read_u32("coding mnemonic")?;
    validate_coding_mnemonic(mnemonic)?;
    let ascii_compatible_p = cursor.read_bool("coding ascii-compatible")?;
    let charset_list_syms = read_sym_vec(cursor)?;
    let post_read_conversion_sym = read_opt_sym(cursor)?;
    let pre_write_conversion_sym = read_opt_sym(cursor)?;
    let default_char = read_opt_char(cursor)?;
    let for_unibyte = cursor.read_bool("coding for-unibyte")?;
    let len = read_count(cursor, 5, "coding property count")?;
    let mut properties_syms = Vec::with_capacity(len);
    for _ in 0..len {
        properties_syms.push((
            DumpSymId(cursor.read_u32("coding property key")?),
            cursor.read_value()?,
        ));
    }
    let len = read_count(cursor, 9, "coding integer property count")?;
    let mut int_properties = Vec::with_capacity(len);
    for _ in 0..len {
        int_properties.push((
            cursor.read_i64("coding integer property key")?,
            cursor.read_value()?,
        ));
    }
    Ok(DumpCodingAttrs {
        base_name_sym,
        coding_type_sym,
        mnemonic,
        ascii_compatible_p,
        charset_list_syms,
        post_read_conversion_sym,
        pre_write_conversion_sym,
        default_char,
        for_unibyte,
        properties_syms,
        int_properties,
        bootstrap_recipe: read_recipe(cursor)?,
    })
}

fn write_registered_eol(out: &mut Vec<u8>, eol: &DumpRegisteredEol) {
    match eol {
        DumpRegisteredEol::Fixed(eol) => {
            write_u8(out, 0);
            write_u8(
                out,
                match eol {
                    DumpFixedEol::Unix => 0,
                    DumpFixedEol::Dos => 1,
                    DumpFixedEol::Mac => 2,
                },
            );
        }
        DumpRegisteredEol::Subsidiaries(names) => {
            write_u8(out, 1);
            for name in names {
                write_u32(out, name.0);
            }
        }
    }
}

fn read_registered_eol(cursor: &mut Cursor<'_>) -> Result<DumpRegisteredEol, DumpError> {
    match cursor.read_u8("registered coding EOL tag")? {
        0 => Ok(DumpRegisteredEol::Fixed(
            match cursor.read_u8("fixed coding EOL tag")? {
                0 => DumpFixedEol::Unix,
                1 => DumpFixedEol::Dos,
                2 => DumpFixedEol::Mac,
                tag => return Err(invalid_tag("fixed coding EOL", tag)),
            },
        )),
        1 => Ok(DumpRegisteredEol::Subsidiaries([
            DumpSymId(cursor.read_u32("coding unix subsidiary")?),
            DumpSymId(cursor.read_u32("coding dos subsidiary")?),
            DumpSymId(cursor.read_u32("coding mac subsidiary")?),
        ])),
        tag => Err(invalid_tag("registered coding EOL", tag)),
    }
}

fn write_recipe(
    out: &mut Vec<u8>,
    recipe: Option<&DumpBootstrapCodecRecipe>,
) -> Result<(), DumpError> {
    let Some(recipe) = recipe else {
        write_u8(out, 0);
        return Ok(());
    };
    write_u8(out, 1);
    match recipe {
        DumpBootstrapCodecRecipe::Utf8 { bom } => {
            write_u8(out, 0);
            write_bom(out, *bom);
        }
        DumpBootstrapCodecRecipe::Utf16 { endian, bom } => {
            write_u8(out, 1);
            write_u8(
                out,
                match endian {
                    DumpCodecEndian::Big => 0,
                    DumpCodecEndian::Little => 1,
                },
            );
            write_bom(out, *bom);
        }
        DumpBootstrapCodecRecipe::RawText => write_u8(out, 2),
        DumpBootstrapCodecRecipe::RawTextMultibyte => write_u8(out, 3),
        DumpBootstrapCodecRecipe::EmacsMule => write_u8(out, 4),
        DumpBootstrapCodecRecipe::SingleByte(codec) => {
            write_u8(out, 5);
            write_u8(
                out,
                match codec {
                    DumpSingleByteCodec::Iso8859_1 => 0,
                    DumpSingleByteCodec::Iso8859_9 => 1,
                    DumpSingleByteCodec::Iso8859_15 => 2,
                },
            );
        }
        DumpBootstrapCodecRecipe::Ascii => write_u8(out, 6),
        DumpBootstrapCodecRecipe::EncodingRs {
            canonical_label,
            source_charset,
        } => {
            write_u8(out, 7);
            write_len(out, canonical_label.len(), "encoding label length")?;
            out.extend_from_slice(canonical_label.as_bytes());
            write_opt_sym(out, *source_charset);
        }
    }
    Ok(())
}

fn read_recipe(cursor: &mut Cursor<'_>) -> Result<Option<DumpBootstrapCodecRecipe>, DumpError> {
    if !cursor.read_bool("bootstrap recipe present")? {
        return Ok(None);
    }
    let recipe = match cursor.read_u8("bootstrap recipe tag")? {
        0 => DumpBootstrapCodecRecipe::Utf8 {
            bom: read_bom(cursor)?,
        },
        1 => DumpBootstrapCodecRecipe::Utf16 {
            endian: match cursor.read_u8("codec endian tag")? {
                0 => DumpCodecEndian::Big,
                1 => DumpCodecEndian::Little,
                tag => return Err(invalid_tag("codec endian", tag)),
            },
            bom: read_bom(cursor)?,
        },
        2 => DumpBootstrapCodecRecipe::RawText,
        3 => DumpBootstrapCodecRecipe::RawTextMultibyte,
        4 => DumpBootstrapCodecRecipe::EmacsMule,
        5 => {
            DumpBootstrapCodecRecipe::SingleByte(match cursor.read_u8("single-byte codec tag")? {
                0 => DumpSingleByteCodec::Iso8859_1,
                1 => DumpSingleByteCodec::Iso8859_9,
                2 => DumpSingleByteCodec::Iso8859_15,
                tag => return Err(invalid_tag("single-byte codec", tag)),
            })
        }
        6 => DumpBootstrapCodecRecipe::Ascii,
        7 => {
            let len = read_count(cursor, 1, "encoding label length")?;
            let label = cursor.read_exact(len, "encoding label bytes")?;
            let canonical_label = std::str::from_utf8(label)
                .map_err(|_| format_error("encoding label is not UTF-8"))?
                .to_owned();
            validate_encoding_label(&canonical_label)?;
            DumpBootstrapCodecRecipe::EncodingRs {
                canonical_label,
                source_charset: read_opt_sym(cursor)?,
            }
        }
        tag => return Err(invalid_tag("bootstrap recipe", tag)),
    };
    Ok(Some(recipe))
}

fn validate_alias_list(aliases: &DumpAliasList) -> Result<(), DumpError> {
    match aliases {
        DumpAliasList::Pending(names) if !names.is_empty() => Ok(()),
        DumpAliasList::Pending(_) => {
            Err(format_error("coding alias list must have a nonempty head"))
        }
        DumpAliasList::Materialized(DumpValue::Cons(_)) => Ok(()),
        DumpAliasList::Materialized(
            DumpValue::Nil
            | DumpValue::True
            | DumpValue::Int(_)
            | DumpValue::Float(_)
            | DumpValue::Symbol(_)
            | DumpValue::Str(_)
            | DumpValue::Vector(_)
            | DumpValue::CharTable(_)
            | DumpValue::SubCharTable(_)
            | DumpValue::BoolVector(_)
            | DumpValue::Record(_)
            | DumpValue::TsCompiledQuery(_)
            | DumpValue::FontSpec(_)
            | DumpValue::FontEntity(_)
            | DumpValue::HashTable(_)
            | DumpValue::Obarray(_)
            | DumpValue::Lambda(_)
            | DumpValue::Macro(_)
            | DumpValue::Subr(_)
            | DumpValue::ByteCode(_)
            | DumpValue::Marker(_)
            | DumpValue::Overlay(_)
            | DumpValue::Buffer(_)
            | DumpValue::Window(_)
            | DumpValue::Frame(_)
            | DumpValue::Timer(_)
            | DumpValue::Bignum(_)
            | DumpValue::Unbound,
        ) => Err(format_error("coding alias list must have a nonempty head")),
    }
}

fn validate_encoding_label(label: &str) -> Result<(), DumpError> {
    match encoding_rs::Encoding::for_label(label.as_bytes()) {
        Some(encoding) if encoding.name() == label => Ok(()),
        Some(_) | None => Err(format_error(format!(
            "invalid or noncanonical encoding label {label:?}"
        ))),
    }
}

fn write_bom(out: &mut Vec<u8>, bom: DumpCodecBom) {
    write_u8(
        out,
        match bom {
            DumpCodecBom::Without => 0,
            DumpCodecBom::Declared => 1,
            DumpCodecBom::Auto => 2,
        },
    );
}

fn read_bom(cursor: &mut Cursor<'_>) -> Result<DumpCodecBom, DumpError> {
    match cursor.read_u8("codec BOM tag")? {
        0 => Ok(DumpCodecBom::Without),
        1 => Ok(DumpCodecBom::Declared),
        2 => Ok(DumpCodecBom::Auto),
        tag => Err(invalid_tag("codec BOM", tag)),
    }
}

fn write_sym_vec(out: &mut Vec<u8>, syms: &[DumpSymId]) -> Result<(), DumpError> {
    write_len(out, syms.len(), "symbol vector count")?;
    for sym in syms {
        write_u32(out, sym.0);
    }
    Ok(())
}

fn read_sym_vec(cursor: &mut Cursor<'_>) -> Result<Vec<DumpSymId>, DumpError> {
    let len = read_count(cursor, 4, "symbol vector count")?;
    let mut syms = Vec::with_capacity(len);
    for _ in 0..len {
        syms.push(DumpSymId(cursor.read_u32("symbol vector element")?));
    }
    Ok(syms)
}

fn write_opt_sym(out: &mut Vec<u8>, sym: Option<DumpSymId>) {
    write_bool(out, sym.is_some());
    if let Some(sym) = sym {
        write_u32(out, sym.0);
    }
}

fn read_opt_sym(cursor: &mut Cursor<'_>) -> Result<Option<DumpSymId>, DumpError> {
    if cursor.read_bool("optional symbol present")? {
        Ok(Some(DumpSymId(cursor.read_u32("optional symbol")?)))
    } else {
        Ok(None)
    }
}

fn write_opt_char(out: &mut Vec<u8>, value: Option<char>) {
    write_bool(out, value.is_some());
    if let Some(value) = value {
        write_u32(out, value as u32);
    }
}

fn read_opt_char(cursor: &mut Cursor<'_>) -> Result<Option<char>, DumpError> {
    if cursor.read_bool("optional char present")? {
        Ok(Some(read_char(cursor, "coding default char")?))
    } else {
        Ok(None)
    }
}

fn read_char(cursor: &mut Cursor<'_>, what: &str) -> Result<char, DumpError> {
    let value = cursor.read_u32(what)?;
    char::from_u32(value)
        .ok_or_else(|| format_error(format!("{what} has invalid char scalar {value}")))
}

fn write_len(out: &mut Vec<u8>, len: usize, what: &str) -> Result<(), DumpError> {
    write_u64(out, count_u64(len, what)?);
    Ok(())
}

fn read_count(cursor: &mut Cursor<'_>, stride: usize, what: &str) -> Result<usize, DumpError> {
    let len = to_usize(cursor.read_u64(what)?, what)?;
    if len > cursor.remaining() / stride {
        return Err(format_error(format!("{what} exceeds remaining payload")));
    }
    Ok(len)
}

fn count_u64(count: usize, what: &str) -> Result<u64, DumpError> {
    u64::try_from(count).map_err(|_| DumpError::SerializationError(format!("{what} overflows u64")))
}

fn to_usize(count: u64, what: &str) -> Result<usize, DumpError> {
    usize::try_from(count).map_err(|_| format_error(format!("{what} overflows usize")))
}

fn format_error(message: impl Into<String>) -> DumpError {
    DumpError::ImageFormatError(message.into())
}
fn invalid_tag(what: &str, tag: u8) -> DumpError {
    format_error(format!("unknown {what} tag {tag}"))
}

pub(crate) fn empty_coding_system_manager() -> DumpCodingSystemManager {
    DumpCodingSystemManager {
        attrs: Vec::new(),
        specs: Vec::new(),
        bindings: Vec::new(),
        definition_order_syms: Vec::new(),
        priority_syms: Vec::new(),
        keyboard_coding_sym: None,
        terminal_coding_sym: None,
        sjis_coding_sym: None,
        big5_coding_sym: None,
    }
}

#[cfg(test)]
#[path = "coding_system_image/tests/coding_system_image_test.rs"]
mod tests;

#[cfg(test)]
#[path = "coding_system_image/tests/enum_decode_test.rs"]
mod enum_decode_tests;
