//! Typed, name-based configuration protocol for renderer effects.
//!
//! `VisualConfig` is the complete control-plane snapshot while
//! `EffectsConfig` remains the renderer's strongly typed shader storage.
//! Both registries mutate and inspect their strongly typed Rust structs
//! directly without round-tripping through JSON.

use crate::{EffectsConfig, VisualConfig, types::Color};
use std::fmt;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub enum EffectValue {
    Bool(bool),
    Integer(i64),
    Number(f64),
    Symbol(String),
    String(String),
    List(Vec<EffectValue>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EffectName(String);

impl EffectName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for EffectName {
    fn from(name: String) -> Self {
        Self(name)
    }
}

impl From<&str> for EffectName {
    fn from(name: &str) -> Self {
        Self(name.to_owned())
    }
}

impl fmt::Display for EffectName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EffectPropertyName(String);

impl EffectPropertyName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for EffectPropertyName {
    fn from(name: String) -> Self {
        Self(name)
    }
}

impl From<&str> for EffectPropertyName {
    fn from(name: &str) -> Self {
        Self(name.to_owned())
    }
}

impl fmt::Display for EffectPropertyName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EffectOperation {
    Set {
        effect: EffectName,
        properties: Vec<(EffectPropertyName, EffectValue)>,
    },
    Reset {
        effect: EffectName,
    },
}

impl EffectOperation {
    pub fn set<E, P, I>(effect: E, properties: I) -> Self
    where
        E: Into<EffectName>,
        P: Into<EffectPropertyName>,
        I: IntoIterator<Item = (P, EffectValue)>,
    {
        Self::Set {
            effect: effect.into(),
            properties: properties
                .into_iter()
                .map(|(name, value)| (name.into(), value))
                .collect(),
        }
    }

    pub fn reset(effect: impl Into<EffectName>) -> Self {
        Self::Reset {
            effect: effect.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectConfigError {
    message: String,
}

impl EffectConfigError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub(crate) fn unknown_effect(public_name: &str) -> Self {
        Self::new(format!("unknown effect `{public_name}`"))
    }

    pub(crate) fn unknown_property(effect: &str, property: &str) -> Self {
        Self::new(format!("effect `{effect}` has no property `{property}`"))
    }

    pub(crate) fn from_apply_error(effect: &str, property: &str, error: ApplyValueError) -> Self {
        match error {
            ApplyValueError::Expected(expected) => Self::new(format!(
                "effect `{effect}` property `{property}` expects {expected}"
            )),
            ApplyValueError::InvalidConfig(detail) => {
                Self::new(format!("invalid effect configuration: {detail}"))
            }
        }
    }
}

impl fmt::Display for EffectConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for EffectConfigError {}

/// Typed validation failure produced when assigning an [`EffectValue`] into
/// a strongly typed effect property field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyValueError {
    Expected(&'static str),
    InvalidConfig(String),
}

/// Typed property-level read/write interface implemented by every effect
/// config struct via `effect_config!` or `effect_schema!`.
pub(crate) trait EffectRecord {
    fn set_effect_property(
        &mut self,
        effect_public: &str,
        property_public: &str,
        property_key: &str,
        value: &EffectValue,
    ) -> Result<(), EffectConfigError>;

    fn get_effect_values(&self) -> Vec<(String, EffectValue)>;
}

pub(crate) fn apply_record_properties(
    record: &mut dyn EffectRecord,
    effect_public: &str,
    properties: &[(EffectPropertyName, EffectValue)],
) -> Result<(), EffectConfigError> {
    for (property, value) in properties {
        let property_key = rust_name(property.as_str());
        record.set_effect_property(effect_public, property.as_str(), &property_key, value)?;
    }
    Ok(())
}

impl EffectsConfig {
    /// Apply all operations to a new snapshot. The receiver is never mutated,
    /// so callers publish only after every operation validates.
    pub fn apply_effects(&self, operations: &[EffectOperation]) -> Result<Self, EffectConfigError> {
        let mut updated = self.clone();
        for operation in operations {
            updated.apply_effect_operation_in_place(operation)?;
        }
        Ok(updated)
    }

    pub fn effect_names(&self) -> Vec<String> {
        Self::registered_effect_names()
    }

    pub fn effect_values(
        &self,
        effect: &str,
    ) -> Result<Vec<(String, EffectValue)>, EffectConfigError> {
        self.effect_values_typed(effect)
    }

    /// Baseline for a buffer/window-local cursor profile: every cursor effect
    /// with an `enabled` property starts disabled, independent of its global
    /// Rust default. The selected profile then enables only named entries.
    pub fn cursor_profile_baseline() -> Self {
        let defaults = Self::default();
        let disable = defaults
            .effect_names()
            .into_iter()
            .filter(|name| name.starts_with("cursor-"))
            .filter(|name| {
                defaults.effect_values(name).is_ok_and(|properties| {
                    properties.iter().any(|(property, _)| property == "enabled")
                })
            })
            .map(|name| EffectOperation::set(name, [("enabled", EffectValue::Bool(false))]))
            .collect::<Vec<_>>();
        defaults
            .apply_effects(&disable)
            .expect("cursor profile baseline is generated from the effect registry")
    }

    /// Catalog with every `enabled` flag cleared.
    ///
    /// Two effects have no `enabled` flag and paint from a style code instead.
    /// Style `0` is their off state. Scroll-bar thickness is not one of them:
    /// GNU paints a scroll bar, and a width is not an animation.
    #[must_use]
    pub fn with_catalog_disabled(&self) -> Self {
        let disable = self
            .effect_names()
            .into_iter()
            .filter(|name| {
                self.effect_values(name).is_ok_and(|properties| {
                    properties.iter().any(|(property, _)| property == "enabled")
                })
            })
            .map(|name| EffectOperation::set(name, [("enabled", EffectValue::Bool(false))]))
            .collect::<Vec<_>>();
        let mut updated = self.apply_effects(&disable).expect(
            "effect registry must be able to disable every effect that has an enabled flag",
        );
        updated.bg_pattern.style = 0;
        updated.mode_line_separator.style = 0;
        updated
    }
}

impl VisualConfig {
    /// Apply all operations to a new snapshot. The receiver is never mutated,
    /// so callers publish only after every operation validates.
    pub fn apply_effects(&self, operations: &[EffectOperation]) -> Result<Self, EffectConfigError> {
        let mut updated = self.clone();
        for operation in operations {
            updated.apply_effect_operation_in_place(operation)?;
        }
        Ok(updated)
    }

    pub fn effect_names(&self) -> Vec<String> {
        Self::registered_effect_names()
    }

    pub fn effect_values(
        &self,
        effect: &str,
    ) -> Result<Vec<(String, EffectValue)>, EffectConfigError> {
        self.effect_values_typed(effect)
    }
}

pub(crate) fn rust_name(name: &str) -> String {
    name.replace('-', "_")
}

pub(crate) fn lisp_name(name: &str) -> String {
    name.replace('_', "-")
}

pub(crate) fn validate_f32_property(
    property: &str,
    value: &EffectValue,
) -> Result<f32, ApplyValueError> {
    let number = match value {
        EffectValue::Number(v) => *v,
        EffectValue::Integer(v) => *v as f64,
        _ => return Err(ApplyValueError::Expected("a number")),
    };
    if !number.is_finite() {
        return Err(ApplyValueError::Expected("a finite number"));
    }
    if number.abs() > f64::from(f32::MAX) {
        return Err(ApplyValueError::Expected(
            "a number representable by the renderer",
        ));
    }
    if is_unit_interval(property) && !(0.0..=1.0).contains(&number) {
        return Err(ApplyValueError::Expected("a number between 0 and 1"));
    }
    if property == "fps" && (number <= 0.0 || number.fract() != 0.0) {
        return Err(ApplyValueError::Expected("a positive integer"));
    }
    if number < 0.0 && !allows_negative(property) {
        return Err(ApplyValueError::Expected("a non-negative number"));
    }
    if property.ends_with("_pct") && number > 100.0 {
        return Err(ApplyValueError::Expected("a percentage between 0 and 100"));
    }
    Ok(number as f32)
}

pub(crate) fn validate_u64_property(
    property: &str,
    value: &EffectValue,
    max_value: u64,
) -> Result<u64, ApplyValueError> {
    let number = match value {
        EffectValue::Number(v) => *v,
        EffectValue::Integer(v) => *v as f64,
        _ => return Err(ApplyValueError::Expected("an integer")),
    };
    if !number.is_finite() {
        return Err(ApplyValueError::Expected("a finite number"));
    }
    if is_unit_interval(property) && !(0.0..=1.0).contains(&number) {
        return Err(ApplyValueError::Expected("a number between 0 and 1"));
    }
    if property == "fps" && (number <= 0.0 || number.fract() != 0.0) {
        return Err(ApplyValueError::Expected("a positive integer"));
    }
    if number < 0.0 && !allows_negative(property) {
        return Err(ApplyValueError::Expected("a non-negative number"));
    }
    if property.ends_with("_pct") && number > 100.0 {
        return Err(ApplyValueError::Expected("a percentage between 0 and 100"));
    }
    if number.fract() != 0.0 || number < 0.0 || number > u64::MAX as f64 {
        return Err(ApplyValueError::Expected("a non-negative integer"));
    }
    let integer = number as u64;
    if integer > max_value {
        return Err(ApplyValueError::InvalidConfig(format!(
            "invalid value: integer `{integer}`, expected u32/usize in range"
        )));
    }
    Ok(integer)
}

pub(crate) fn validate_i64_property(
    property: &str,
    value: &EffectValue,
    min_value: i64,
    max_value: i64,
) -> Result<i64, ApplyValueError> {
    let number = match value {
        EffectValue::Number(v) => *v,
        EffectValue::Integer(v) => *v as f64,
        _ => return Err(ApplyValueError::Expected("an integer")),
    };
    if !number.is_finite() {
        return Err(ApplyValueError::Expected("a finite number"));
    }
    if is_unit_interval(property) && !(0.0..=1.0).contains(&number) {
        return Err(ApplyValueError::Expected("a number between 0 and 1"));
    }
    if property == "fps" && (number <= 0.0 || number.fract() != 0.0) {
        return Err(ApplyValueError::Expected("a positive integer"));
    }
    if number < 0.0 && !allows_negative(property) {
        return Err(ApplyValueError::Expected("a non-negative number"));
    }
    if property.ends_with("_pct") && number > 100.0 {
        return Err(ApplyValueError::Expected("a percentage between 0 and 100"));
    }
    if number.fract() != 0.0 || number < i64::MIN as f64 || number > i64::MAX as f64 {
        return Err(ApplyValueError::Expected("an integer"));
    }
    let integer = number as i64;
    if integer < min_value || integer > max_value {
        return Err(ApplyValueError::InvalidConfig(format!(
            "invalid value: integer `{integer}`, expected i32 in range"
        )));
    }
    Ok(integer)
}

pub(crate) fn validate_duration_property(value: &EffectValue) -> Result<Duration, ApplyValueError> {
    match value {
        EffectValue::Number(seconds) if seconds.is_finite() && *seconds >= 0.0 => {
            let whole = seconds.trunc() as u64;
            let nanos = (seconds.fract() * 1_000_000_000.0).round() as u64;
            Ok(Duration::new(
                whole + nanos / 1_000_000_000,
                (nanos % 1_000_000_000) as u32,
            ))
        }
        EffectValue::Integer(seconds) if *seconds >= 0 => Ok(Duration::from_secs(*seconds as u64)),
        _ => Err(ApplyValueError::Expected(
            "a non-negative number of seconds",
        )),
    }
}

pub(crate) fn duration_to_effect_value(duration: Duration) -> EffectValue {
    EffectValue::Number(
        duration.as_secs() as f64 + f64::from(duration.subsec_nanos()) / 1_000_000_000.0,
    )
}

pub(crate) fn parse_color_rgb(value: &EffectValue) -> Result<(f32, f32, f32), ApplyValueError> {
    match value {
        EffectValue::String(text) => parse_linear_color(text, 3)
            .map(|(r, g, b, _)| (r, g, b))
            .ok_or(ApplyValueError::Expected("a #RRGGBB or #RRGGBBAA color")),
        _ => Err(ApplyValueError::Expected("a color")),
    }
}

pub(crate) fn parse_color_rgba(
    value: &EffectValue,
) -> Result<(f32, f32, f32, f32), ApplyValueError> {
    match value {
        EffectValue::String(text) => parse_linear_color(text, 4)
            .ok_or(ApplyValueError::Expected("a #RRGGBB or #RRGGBBAA color")),
        _ => Err(ApplyValueError::Expected("a color")),
    }
}

pub(crate) fn parse_color_list_rgba(
    value: &EffectValue,
) -> Result<Vec<(f32, f32, f32, f32)>, ApplyValueError> {
    match value {
        EffectValue::List(values) => values
            .iter()
            .map(|item| match item {
                EffectValue::String(text) => parse_linear_color(text, 4).ok_or(
                    ApplyValueError::Expected("a list of #RRGGBB or #RRGGBBAA colors"),
                ),
                _ => Err(ApplyValueError::Expected(
                    "a list of #RRGGBB or #RRGGBBAA colors",
                )),
            })
            .collect(),
        _ => Err(ApplyValueError::Expected("a list of colors")),
    }
}

fn parse_linear_color(text: &str, max_components: usize) -> Option<(f32, f32, f32, f32)> {
    let hex = text.strip_prefix('#')?;
    let requested_components = match hex.len() {
        6 => 3,
        8 => 4,
        _ => return None,
    };
    if requested_components > max_components {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    let a = if requested_components == 4 {
        u8::from_str_radix(&hex[6..8], 16).ok()?
    } else {
        u8::MAX
    };
    let linear = Color::from_u8(r, g, b, a).srgb_to_linear();
    Some((linear.r, linear.g, linear.b, linear.a))
}

pub(crate) fn format_linear_color_rgb((r, g, b): (f32, f32, f32)) -> EffectValue {
    let srgb = Color::new(r, g, b, 1.0).linear_to_srgb();
    EffectValue::String(format!(
        "#{:02X}{:02X}{:02X}",
        (srgb.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (srgb.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (srgb.b.clamp(0.0, 1.0) * 255.0).round() as u8,
    ))
}

pub(crate) fn format_linear_color_rgba((r, g, b, a): (f32, f32, f32, f32)) -> EffectValue {
    let srgb = Color::new(r, g, b, a).linear_to_srgb();
    EffectValue::String(format!(
        "#{:02X}{:02X}{:02X}{:02X}",
        (srgb.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (srgb.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (srgb.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        (srgb.a.clamp(0.0, 1.0) * 255.0).round() as u8,
    ))
}

/// Zero-JSON serde serializer extracting the canonical variant name of a unit enum.
pub(crate) fn serialize_symbol_enum<T: serde::Serialize>(value: &T) -> String {
    value
        .serialize(SymbolEnumSerializer)
        .expect("symbol effect enum serializes as a unit variant or string")
}

/// Zero-JSON serde deserializer parsing a symbol string into a unit enum.
pub(crate) fn deserialize_symbol_enum<T: serde::de::DeserializeOwned>(
    value: &EffectValue,
) -> Result<T, ApplyValueError> {
    let EffectValue::Symbol(name) = value else {
        return Err(ApplyValueError::Expected("a symbol"));
    };
    let deserializer = serde::de::value::StrDeserializer::<serde::de::value::Error>::new(name);
    T::deserialize(deserializer).map_err(|error| ApplyValueError::InvalidConfig(error.to_string()))
}

struct SymbolEnumSerializer;

#[derive(Debug)]
struct SymbolSerError;

impl fmt::Display for SymbolSerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unsupported symbol enum serialization")
    }
}

impl std::error::Error for SymbolSerError {}

impl serde::ser::Error for SymbolSerError {
    fn custom<T: fmt::Display>(_msg: T) -> Self {
        Self
    }
}

impl serde::Serializer for SymbolEnumSerializer {
    type Ok = String;
    type Error = SymbolSerError;
    type SerializeSeq = serde::ser::Impossible<String, SymbolSerError>;
    type SerializeTuple = serde::ser::Impossible<String, SymbolSerError>;
    type SerializeTupleStruct = serde::ser::Impossible<String, SymbolSerError>;
    type SerializeTupleVariant = serde::ser::Impossible<String, SymbolSerError>;
    type SerializeMap = serde::ser::Impossible<String, SymbolSerError>;
    type SerializeStruct = serde::ser::Impossible<String, SymbolSerError>;
    type SerializeStructVariant = serde::ser::Impossible<String, SymbolSerError>;

    fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
        Ok(v.to_owned())
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        Ok(variant.to_owned())
    }

    fn serialize_bool(self, _: bool) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_i8(self, _: i8) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_i16(self, _: i16) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_i32(self, _: i32) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_i64(self, _: i64) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_u8(self, _: u8) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_u16(self, _: u16) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_u32(self, _: u32) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_u64(self, _: u64) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_f32(self, _: f32) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_f64(self, _: f64) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_char(self, _: char) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_some<T: ?Sized + serde::Serialize>(self, _: &T) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_newtype_struct<T: ?Sized + serde::Serialize>(
        self,
        _: &'static str,
        v: &T,
    ) -> Result<Self::Ok, Self::Error> {
        v.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + serde::Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<Self::Ok, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        Err(SymbolSerError)
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        Err(SymbolSerError)
    }
}

fn allows_negative(property: &str) -> bool {
    matches!(
        property,
        "angle" | "angle_offset" | "offset" | "offset_x" | "offset_y" | "rotation" | "row_offset"
    )
}

/// What a numeric property's own name says about it.
///
/// The single place the registry's name-keyed number rules are *published*
/// rather than merely enforced. The typed numeric validators apply the same
/// predicates when a value arrives; this states them ahead of time so a
/// customization widget can be built with the right bounds instead of
/// discovering them by having a value rejected underneath it.
#[must_use]
pub const fn kind_for_number_property(property: &str) -> crate::effect_config::PropertyKind {
    use crate::effect_config::PropertyKind;
    if konst_contains(property, b"opacity") {
        PropertyKind::UnitInterval
    } else if konst_ends_with(property, b"_pct") {
        PropertyKind::Percentage
    } else {
        PropertyKind::Number
    }
}

const fn konst_contains(haystack: &str, needle: &[u8]) -> bool {
    let hay = haystack.as_bytes();
    if needle.len() > hay.len() {
        return false;
    }
    let mut start = 0;
    while start + needle.len() <= hay.len() {
        let mut i = 0;
        let mut same = true;
        while i < needle.len() {
            if hay[start + i] != needle[i] {
                same = false;
                break;
            }
            i += 1;
        }
        if same {
            return true;
        }
        start += 1;
    }
    false
}

const fn konst_ends_with(haystack: &str, suffix: &[u8]) -> bool {
    let hay = haystack.as_bytes();
    if suffix.len() > hay.len() {
        return false;
    }
    let offset = hay.len() - suffix.len();
    let mut i = 0;
    while i < suffix.len() {
        if hay[offset + i] != suffix[i] {
            return false;
        }
        i += 1;
    }
    true
}

fn is_unit_interval(property: &str) -> bool {
    property.contains("opacity")
        || matches!(
            property,
            "flicker" | "lightness" | "saturation" | "thumb_radius" | "trail_size"
        )
}
