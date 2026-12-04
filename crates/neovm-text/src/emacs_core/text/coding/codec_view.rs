//! Exact registered attributes presented to the existing codec engines.
//!
//! Public names select specs; specs select shared attributes and carry their
//! own EOL policy. In particular, an attributes object's base name is metadata,
//! not a name to resolve again after that public binding has been replaced.

use std::collections::HashMap;

use neovm_value::gc_trace::GcTrace;
use neovm_value::intern::SymId;
use neovm_value::value::Value;

use super::registry::{FixedEol, RegisteredEol};
use super::{CodingSystemInfo, EolType};
use crate::encoding::RuntimeCodingSystem;

/// Byte order used by a native bootstrap recipe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodecEndian {
    Big,
    Little,
}

/// Compiled signature policy, independent of a public coding name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodecBom {
    Without,
    Declared,
    Auto,
}

/// Existing single-byte codec bodies used by abbreviated native definitions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SingleByteCodec {
    Iso8859_1,
    Iso8859_9,
    Iso8859_15,
}

/// Missing codec parameters supplied explicitly by a bootstrap registration.
///
/// This belongs to the attributes instance. A new Lisp definition never
/// acquires a recipe because its name resembles a bootstrap name. EOL remains
/// in the spec, and UTF auto-detection targets remain in the attributes.
#[derive(Clone, Copy, Debug)]
pub enum BootstrapCodecRecipe {
    Utf8 {
        bom: CodecBom,
    },
    Utf16 {
        endian: CodecEndian,
        bom: CodecBom,
    },
    RawText,
    RawTextMultibyte,
    EmacsMule,
    SingleByte(SingleByteCodec),
    Ascii,
    EncodingRs {
        encoding: &'static encoding_rs::Encoding,
        source_charset: Option<SymId>,
    },
}

/// Shared compiled attributes, excluding the per-spec EOL and alias list.
///
/// These Values and actual symbol identities are World roots while the attrs
/// are reachable. Copying their contents into a setup surviving a callback or
/// registry mutation does not independently root that setup.
#[derive(Clone, Debug)]
pub(crate) struct CodingAttrs {
    pub(crate) base_name: SymId,
    pub(crate) coding_type: SymId,
    pub(crate) mnemonic: char,
    pub(crate) ascii_compatible_p: bool,
    pub(crate) charset_list: Vec<SymId>,
    pub(crate) post_read_conversion: Option<SymId>,
    pub(crate) pre_write_conversion: Option<SymId>,
    pub(crate) default_char: Option<char>,
    pub(crate) for_unibyte: bool,
    pub(crate) properties: HashMap<SymId, Value>,
    pub(crate) int_properties: HashMap<i64, Value>,
    pub(crate) bootstrap_recipe: Option<BootstrapCodecRecipe>,
}

impl CodingAttrs {
    /// Consume a definition DTO, preserving the caller's original symbol.
    ///
    /// `info.name` may have passed through a legacy spelling-based builder;
    /// it must not replace `supplied_name`, including an uninterned symbol.
    /// The caller publishes `info.eol_type` separately on the new spec.
    pub(crate) fn from_definition(supplied_name: SymId, info: CodingSystemInfo) -> Self {
        Self {
            base_name: supplied_name,
            coding_type: info.coding_type,
            mnemonic: info.mnemonic,
            ascii_compatible_p: info.ascii_compatible_p,
            charset_list: info.charset_list,
            post_read_conversion: info.post_read_conversion,
            pre_write_conversion: info.pre_write_conversion,
            default_char: info.default_char,
            for_unibyte: info.for_unibyte,
            properties: info.properties,
            int_properties: info.int_properties,
            bootstrap_recipe: None,
        }
    }

    /// Only bootstrap registration sites choose this additional codec data.
    pub(crate) fn from_bootstrap(
        supplied_name: SymId,
        info: CodingSystemInfo,
        recipe: BootstrapCodecRecipe,
    ) -> Self {
        let mut attrs = Self::from_definition(supplied_name, info);
        attrs.bootstrap_recipe = Some(recipe);
        attrs
    }

    /// Compatibility projection for helpers that still consume the old DTO.
    ///
    /// This clones the payload; it does not perform a registry lookup or infer
    /// EOL from a name. Prefer the borrowed attrs view for migrated helpers.
    pub(crate) fn to_definition_dto(&self, eol_type: EolType) -> CodingSystemInfo {
        CodingSystemInfo {
            name: self.base_name,
            coding_type: self.coding_type,
            mnemonic: self.mnemonic,
            eol_type,
            ascii_compatible_p: self.ascii_compatible_p,
            charset_list: self.charset_list.clone(),
            post_read_conversion: self.post_read_conversion,
            pre_write_conversion: self.pre_write_conversion,
            default_char: self.default_char,
            for_unibyte: self.for_unibyte,
            properties: self.properties.clone(),
            int_properties: self.int_properties.clone(),
        }
    }

    pub(crate) fn definition_plist(&self) -> Option<Value> {
        self.internal_property(super::PLIST_VERBATIM_KEY)
    }

    pub(crate) fn internal_property(&self, key: i64) -> Option<Value> {
        self.int_properties.get(&key).copied()
    }

    pub(crate) fn property(&self, key: SymId) -> Option<Value> {
        self.properties.get(&key).copied()
    }

    pub(crate) fn definition_property(&self, key: SymId) -> Option<Value> {
        let mut plist = self.definition_plist()?;
        while plist.is_cons() {
            let rest = plist.cons_cdr();
            if !rest.is_cons() {
                return None;
            }
            if plist.cons_car() == Value::from_sym_id(key) {
                return Some(rest.cons_car());
            }
            plist = rest.cons_cdr();
        }
        None
    }

    pub(crate) fn bom(&self) -> CodecBom {
        if self.int_properties.contains_key(&super::UTF_BOM_KEY_SECOND) {
            return CodecBom::Auto;
        }
        let compiled = self
            .internal_property(super::UTF_BOM_KEY_FIRST)
            .or_else(|| self.definition_property(neovm_value::intern::intern(":bom")));
        match compiled {
            Some(value) if value.is_cons() => CodecBom::Auto,
            Some(value) if value.is_t() => CodecBom::Declared,
            Some(_) => CodecBom::Without,
            None => match self.bootstrap_recipe {
                Some(
                    BootstrapCodecRecipe::Utf8 { bom } | BootstrapCodecRecipe::Utf16 { bom, .. },
                ) => bom,
                _ => CodecBom::Without,
            },
        }
    }

    pub(crate) fn bom_targets(&self) -> Option<(Value, Value)> {
        let first = self
            .internal_property(super::UTF_BOM_KEY_FIRST)
            .or_else(|| self.definition_property(neovm_value::intern::intern(":bom")))?;
        if first.is_cons() {
            Some((first.cons_car(), first.cons_cdr()))
        } else {
            Some((first, self.internal_property(super::UTF_BOM_KEY_SECOND)?))
        }
    }

    pub(crate) fn utf16_endian(&self) -> CodecEndian {
        let endian = self
            .internal_property(super::UTF16_ENDIAN_KEY)
            .or_else(|| self.definition_property(neovm_value::intern::intern(":endian")));
        if let Some(endian) = endian {
            if endian.as_bare_symbol_id() == Some(neovm_value::intern::intern("little")) {
                CodecEndian::Little
            } else {
                CodecEndian::Big
            }
        } else if let Some(BootstrapCodecRecipe::Utf16 { endian, .. }) = self.bootstrap_recipe {
            endian
        } else {
            CodecEndian::Big
        }
    }

    pub(crate) fn undecided_null_policy(&self, global: bool) -> Option<bool> {
        if self.coding_type != neovm_value::intern::intern("undecided") {
            return None;
        }
        let policy =
            if let Some(value) = self.int_properties.get(&super::UNDECIDED_KEY_INHIBIT_NULL) {
                super::NullByteInhibition::from_stored(Some(value))
            } else if self.definition_plist().is_some() {
                super::NullByteInhibition::from_definition(
                    self.definition_property(neovm_value::intern::intern(
                        ":inhibit-null-byte-detection",
                    ))
                    .unwrap_or(Value::NIL),
                )
            } else {
                super::NullByteInhibition::Inherit
            };
        Some(policy.resolve(global))
    }

    pub(crate) fn prefers_utf8(&self) -> bool {
        self.internal_property(super::UNDECIDED_KEY_PREFER_UTF8)
            .or_else(|| self.definition_property(neovm_value::intern::intern(":prefer-utf-8")))
            .is_some_and(|value| value.is_truthy())
    }

    pub(crate) fn translation_attr(&self, encode: bool) -> Value {
        let key = if encode {
            super::ENCODE_TRANSLATION_TABLE_KEY
        } else {
            super::DECODE_TRANSLATION_TABLE_KEY
        };
        self.internal_property(key).unwrap_or(Value::NIL)
    }

    pub(crate) fn ccl_spec(&self) -> Option<super::CclCodingSpec> {
        Some(super::CclCodingSpec {
            decoder: self.internal_property(super::CCL_KEY_DECODER)?,
            encoder: self.internal_property(super::CCL_KEY_ENCODER)?,
            valids: self.internal_property(super::CCL_KEY_VALIDS)?,
        })
    }
}

impl GcTrace for CodingAttrs {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        self.trace_roots_with(&mut |value| roots.push(value));
    }

    fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        visit(Value::from_sym_id(self.base_name));
        visit(Value::from_sym_id(self.coding_type));
        for &charset in &self.charset_list {
            visit(Value::from_sym_id(charset));
        }
        for hook in [self.post_read_conversion, self.pre_write_conversion]
            .into_iter()
            .flatten()
        {
            visit(Value::from_sym_id(hook));
        }
        for (&key, &value) in &self.properties {
            visit(Value::from_sym_id(key));
            visit(value);
        }
        for &value in self.int_properties.values() {
            visit(value);
        }
        if let Some(BootstrapCodecRecipe::EncodingRs {
            source_charset: Some(charset),
            ..
        }) = self.bootstrap_recipe
        {
            visit(Value::from_sym_id(charset));
        }
    }
}

/// Short-lived exact lookup result, borrowed under existing World authority.
///
/// The original public argument remains with the caller. `selected` is the
/// current name selected by detection/EOL adjustment, not the attrs' base.
/// This view must not be retained across callbacks or stored in a process
/// carrier; active conversions have both live and setup-snapshot accesses.
#[derive(Clone, Copy)]
pub(crate) struct RegisteredCodingView<'registry> {
    selected: RuntimeCodingSystem,
    attrs: &'registry CodingAttrs,
    eol: RegisteredEol,
}

impl<'registry> RegisteredCodingView<'registry> {
    pub(crate) fn new(
        selected: RuntimeCodingSystem,
        attrs: &'registry CodingAttrs,
        eol: RegisteredEol,
    ) -> Self {
        Self {
            selected,
            attrs,
            eol,
        }
    }

    pub(crate) fn selected(self) -> RuntimeCodingSystem {
        self.selected
    }

    pub(crate) fn attrs(self) -> &'registry CodingAttrs {
        self.attrs
    }

    pub(crate) fn eol(self) -> RegisteredEol {
        self.eol
    }

    /// Coarse EOL policy for existing helpers; `eol` retains subsidiary names.
    pub(crate) fn eol_type(self) -> EolType {
        match self.eol {
            RegisteredEol::Fixed(FixedEol::Unix) => EolType::Unix,
            RegisteredEol::Fixed(FixedEol::Dos) => EolType::Dos,
            RegisteredEol::Fixed(FixedEol::Mac) => EolType::Mac,
            RegisteredEol::Subsidiaries(_) => EolType::Undecided,
        }
    }

    pub(crate) fn subsidiaries(self) -> Option<[SymId; 3]> {
        match self.eol {
            RegisteredEol::Fixed(_) => None,
            RegisteredEol::Subsidiaries(names) => Some(names),
        }
    }

    pub(crate) fn base_name(self) -> SymId {
        self.attrs.base_name
    }

    pub(crate) fn coding_type(self) -> SymId {
        self.attrs.coding_type
    }

    pub(crate) fn charset_list(self) -> &'registry [SymId] {
        &self.attrs.charset_list
    }

    pub(crate) fn ascii_compatible_p(self) -> bool {
        if let Some(value) = self
            .attrs
            .property(neovm_value::intern::intern(":ascii-compatible-p"))
        {
            return value.is_truthy();
        }
        if self.attrs.coding_type == neovm_value::intern::intern("utf-8") {
            return self.attrs.bom() == CodecBom::Without;
        }
        if self.attrs.coding_type == neovm_value::intern::intern("raw-text")
            || self.attrs.coding_type == neovm_value::intern::intern("emacs-mule")
        {
            return true;
        }

        self.attrs.ascii_compatible_p
            || matches!(
                self.attrs.bootstrap_recipe,
                Some(BootstrapCodecRecipe::SingleByte(_) | BootstrapCodecRecipe::Ascii)
            )
    }

    pub(crate) fn for_unibyte(self) -> bool {
        self.attrs.for_unibyte
    }

    pub(crate) fn default_char(self) -> Option<char> {
        self.attrs.default_char
    }

    pub(crate) fn pre_write_conversion(self) -> Option<SymId> {
        self.attrs.pre_write_conversion
    }

    pub(crate) fn post_read_conversion(self) -> Option<SymId> {
        self.attrs.post_read_conversion
    }

    pub(crate) fn bootstrap_recipe(self) -> Option<BootstrapCodecRecipe> {
        self.attrs.bootstrap_recipe
    }
}
