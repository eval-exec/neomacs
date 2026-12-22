//! The `_XSETTINGS_SETTINGS` property format.
//!
//! Layout from the XSETTINGS specification 0.5, as GNU Emacs 31.1 reads it
//! in `parse_settings` (`src/xsettings.c:566-826`):
//!
//! ```text
//! header   CARD8 byte-order, 3 unused, CARD32 serial, CARD32 n-settings
//! setting  CARD8 type, 1 unused, CARD16 name-length, name padded to 4,
//!          CARD32 last-change-serial, then the value:
//!            integer  INT32
//!            string   CARD32 length, bytes padded to 4
//!            color    CARD16 red, blue, green, alpha
//! ```
//!
//! Like GNU, a malformed tail ends the parse and keeps every setting read
//! before it; [`XSettings::end`] says why the parse stopped.

/// The settings one property holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XSettings {
    pub(crate) serial: u32,
    pub(crate) settings: Vec<XSetting>,
    pub(crate) end: ParseEnd,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XSetting {
    pub(crate) name: String,
    pub(crate) last_change_serial: u32,
    pub(crate) value: XSettingValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum XSettingValue {
    Integer(i32),
    String(String),
    Color(XSettingColor),
}

/// A color in the wire's channel order, stored by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct XSettingColor {
    pub(crate) red: u16,
    pub(crate) green: u16,
    pub(crate) blue: u16,
    pub(crate) alpha: u16,
}

/// Why the parse stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParseEnd {
    /// Every announced setting was read.
    Complete,
    /// The property ended inside the header or a setting at `offset`.
    Truncated { offset: usize },
    /// The byte-order byte is neither `LSBFirst` (0) nor `MSBFirst` (1).
    UnknownByteOrder(u8),
    /// A setting at `offset` has a type the specification does not define.
    UnknownType { offset: usize, kind: u8 },
}

impl XSettings {
    /// The integer setting NAME, if the property holds one.
    pub(crate) fn integer(&self, name: &str) -> Option<i32> {
        self.settings
            .iter()
            .find(|setting| setting.name == name)
            .and_then(|setting| match setting.value {
                XSettingValue::Integer(value) => Some(value),
                XSettingValue::String(_) | XSettingValue::Color(_) => None,
            })
    }
}

#[derive(Clone, Copy)]
enum ByteOrder {
    Little,
    Big,
}

/// A bounds-checked cursor over the property bytes.
struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
    order: ByteOrder,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(len)?;
        let taken = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(taken)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    fn u16(&mut self) -> Option<u16> {
        let bytes: [u8; 2] = self.take(2)?.try_into().ok()?;
        Some(match self.order {
            ByteOrder::Little => u16::from_le_bytes(bytes),
            ByteOrder::Big => u16::from_be_bytes(bytes),
        })
    }

    fn u32(&mut self) -> Option<u32> {
        let bytes: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(match self.order {
            ByteOrder::Little => u32::from_le_bytes(bytes),
            ByteOrder::Big => u32::from_be_bytes(bytes),
        })
    }

    /// LEN bytes, then the padding to the next multiple of four.
    fn padded(&mut self, len: usize) -> Option<&'a [u8]> {
        let taken = self.take(len)?;
        self.take(len.next_multiple_of(4) - len)?;
        Some(taken)
    }
}

/// Parse one `_XSETTINGS_SETTINGS` property.
pub(crate) fn parse(bytes: &[u8]) -> XSettings {
    let truncated = |offset| XSettings {
        serial: 0,
        settings: Vec::new(),
        end: ParseEnd::Truncated { offset },
    };
    let order = match bytes.first() {
        None => return truncated(0),
        Some(0) => ByteOrder::Little,
        Some(1) => ByteOrder::Big,
        Some(&other) => {
            return XSettings {
                serial: 0,
                settings: Vec::new(),
                end: ParseEnd::UnknownByteOrder(other),
            };
        }
    };
    let mut reader = Reader {
        bytes,
        offset: 4,
        order,
    };
    let (Some(serial), Some(count)) = (reader.u32(), reader.u32()) else {
        return truncated(bytes.len());
    };
    let mut settings = Vec::new();
    let mut end = ParseEnd::Complete;
    for _ in 0..count {
        let start = reader.offset;
        match read_setting(&mut reader) {
            Ok(setting) => settings.push(setting),
            Err(kind) => {
                end = match kind {
                    SettingError::Truncated => ParseEnd::Truncated { offset: start },
                    SettingError::UnknownType(kind) => ParseEnd::UnknownType {
                        offset: start,
                        kind,
                    },
                };
                break;
            }
        }
    }
    XSettings {
        serial,
        settings,
        end,
    }
}

enum SettingError {
    Truncated,
    UnknownType(u8),
}

fn read_setting(reader: &mut Reader<'_>) -> Result<XSetting, SettingError> {
    use SettingError::Truncated;
    let kind = reader.u8().ok_or(Truncated)?;
    reader.take(1).ok_or(Truncated)?;
    let name_len = usize::from(reader.u16().ok_or(Truncated)?);
    let name = String::from_utf8_lossy(reader.padded(name_len).ok_or(Truncated)?).into_owned();
    let last_change_serial = reader.u32().ok_or(Truncated)?;
    let value = match kind {
        0 => XSettingValue::Integer(reader.u32().ok_or(Truncated)?.cast_signed()),
        1 => {
            let len = usize::try_from(reader.u32().ok_or(Truncated)?).map_err(|_| Truncated)?;
            XSettingValue::String(
                String::from_utf8_lossy(reader.padded(len).ok_or(Truncated)?).into_owned(),
            )
        }
        2 => {
            let red = reader.u16().ok_or(Truncated)?;
            let blue = reader.u16().ok_or(Truncated)?;
            let green = reader.u16().ok_or(Truncated)?;
            let alpha = reader.u16().ok_or(Truncated)?;
            XSettingValue::Color(XSettingColor {
                red,
                green,
                blue,
                alpha,
            })
        }
        other => return Err(SettingError::UnknownType(other)),
    };
    Ok(XSetting {
        name,
        last_change_serial,
        value,
    })
}

#[cfg(test)]
#[path = "tests/parse_test.rs"]
mod tests;
