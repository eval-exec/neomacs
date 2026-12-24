//! Per-frame `backdrop-blur` and `backdrop-blur-radius` parameter decoding.
//!
//! Translates Lisp frame parameter values into strongly-typed protocol values
//! ([`BackdropBlurParamValue`], [`BlurRadius`], [`FrameBackdropBlurOverride`]).

use std::str::FromStr;

use neomacs_display_protocol::{
    BackdropBlurParamValue, BlurRadius, FrameBackdropBlurOverride, MAX_BLUR_RADIUS_PX,
    OsBackdropMaterial,
};
use neovm_value::display_vocab::NeomacsFrameParam;
use neovm_value::error::{Flow, signal};
use neovm_value::value::{Value, ValueKind};
use strum::VariantNames;

/// Decode a `backdrop-blur` frame parameter value.
///
/// Accepted forms:
/// - `nil`: inherit global blur configuration
/// - `t` or `auto`: enable blur using global/default radius and material
/// - `disabled` or `none`: explicitly disable blur on this frame
/// - number in `0..=128`: `0` disables blur; positive enables blur at that radius
/// - OS material symbol (`acrylic`, `mica`, `tabbed`, `hud`, `popover`, `sidebar`, `under-window`)
pub fn parse_backdrop_blur(value: Value) -> Result<BackdropBlurParamValue, Flow> {
    match value.kind() {
        ValueKind::Nil => Ok(BackdropBlurParamValue::Inherit),
        ValueKind::T => Ok(BackdropBlurParamValue::Enabled {
            radius: None,
            os_material: None,
        }),
        ValueKind::Fixnum(n) => decode_blur_number(n as f64),
        ValueKind::Float => {
            let Some(number) = value.as_float() else {
                return Err(invalid_backdrop_blur_error(value));
            };
            decode_blur_number(number)
        }
        ValueKind::Symbol(_) => {
            let Some(name) = value.as_bare_symbol_name() else {
                return Err(invalid_backdrop_blur_error(value));
            };
            match name {
                "auto" => Ok(BackdropBlurParamValue::Enabled {
                    radius: None,
                    os_material: None,
                }),
                "disabled" | "none" => Ok(BackdropBlurParamValue::Disabled),
                other => match OsBackdropMaterial::from_str(other) {
                    Ok(material) => Ok(BackdropBlurParamValue::Enabled {
                        radius: None,
                        os_material: Some(material),
                    }),
                    Err(_) => Err(invalid_backdrop_blur_error(value)),
                },
            }
        }
        _ => Err(invalid_backdrop_blur_error(value)),
    }
}

/// Decode a `backdrop-blur-radius` frame parameter value.
///
/// Accepted forms:
/// - `nil`: inherit radius from `backdrop-blur` or global configuration
/// - number in `0..=128`: explicit logical blur radius (`0` disables blur)
pub fn parse_backdrop_blur_radius(value: Value) -> Result<Option<BlurRadius>, Flow> {
    if value.is_nil() {
        return Ok(None);
    }
    let number = match value.kind() {
        ValueKind::Fixnum(n) => n as f64,
        ValueKind::Float => {
            let Some(number) = value.as_float() else {
                return Err(signal(
                    "wrong-type-argument",
                    vec![Value::symbol("numberp"), value],
                ));
            };
            number
        }
        _ => {
            return Err(signal(
                "wrong-type-argument",
                vec![Value::symbol("numberp"), value],
            ));
        }
    };
    decode_radius_number(number).map(Some)
}

/// Validate a Neomacs extension frame parameter value before mutating a frame
/// or allocating a new one.
pub fn validate_neomacs_frame_param(param: NeomacsFrameParam, value: Value) -> Result<(), Flow> {
    match param {
        NeomacsFrameParam::BackdropBlur => parse_backdrop_blur(value).map(|_| ()),
        NeomacsFrameParam::BackdropBlurRadius => parse_backdrop_blur_radius(value).map(|_| ()),
    }
}

/// Combine optional raw `backdrop-blur` and `backdrop-blur-radius` frame
/// parameter values into one resolved [`FrameBackdropBlurOverride`].
pub fn resolve_from_parameters(
    blur_value: Option<Value>,
    radius_value: Option<Value>,
) -> Result<FrameBackdropBlurOverride, Flow> {
    let mode = match blur_value {
        Some(value) => parse_backdrop_blur(value)?,
        None => BackdropBlurParamValue::Inherit,
    };
    let radius = match radius_value {
        Some(value) => parse_backdrop_blur_radius(value)?,
        None => None,
    };
    Ok(FrameBackdropBlurOverride::compose(mode, radius))
}

fn decode_blur_number(number: f64) -> Result<BackdropBlurParamValue, Flow> {
    let radius = decode_radius_number(number)?;
    match radius.into_non_zero() {
        Some(nz) => Ok(BackdropBlurParamValue::Enabled {
            radius: Some(nz),
            os_material: None,
        }),
        None => Ok(BackdropBlurParamValue::Disabled),
    }
}

fn decode_radius_number(number: f64) -> Result<BlurRadius, Flow> {
    if !number.is_finite() || !(0.0..=f64::from(MAX_BLUR_RADIUS_PX)).contains(&number) {
        return Err(signal(
            "args-out-of-range",
            vec![
                Value::make_float(0.0),
                Value::make_float(f64::from(MAX_BLUR_RADIUS_PX)),
            ],
        ));
    }
    BlurRadius::try_new(number as f32).map_err(|_| {
        signal(
            "args-out-of-range",
            vec![
                Value::make_float(0.0),
                Value::make_float(f64::from(MAX_BLUR_RADIUS_PX)),
            ],
        )
    })
}

fn invalid_backdrop_blur_error(value: Value) -> Flow {
    signal(
        "error",
        vec![
            Value::string(format!(
                "Invalid backdrop-blur frame parameter; expected nil, t, auto, disabled, a number in 0..={}, or one of: {}",
                MAX_BLUR_RADIUS_PX as u32,
                OsBackdropMaterial::VARIANTS.join(", ")
            )),
            value,
        ],
    )
}
