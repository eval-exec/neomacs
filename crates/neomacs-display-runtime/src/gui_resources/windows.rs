use neovm_core::emacs_core::display_host::GuiResourceQuery;
use winreg::{
    HKCU, HKLM, RegKey, RegValue,
    enums::{REG_EXPAND_SZ, REG_SZ},
    types::FromRegValue,
};

fn decode_reg_string(value: &RegValue, allow_expand_sz: bool) -> Option<String> {
    let valid_type = value.vtype == REG_SZ || (allow_expand_sz && value.vtype == REG_EXPAND_SZ);
    if !valid_type || value.bytes.len() % 2 != 0 {
        return None;
    }
    let mut text = String::from_reg_value(value).ok()?;
    if let Some(end) = text.find('\0') {
        text.truncate(end);
    }
    Some(text)
}

fn string(key: &RegKey, name: &str) -> Option<String> {
    let value = key.get_raw_value(name).ok()?;
    // GNU `w32_get_string_resource_1` (`src/w32reg.c:164`) passes `REG_SZ`
    // strictly, rejecting `REG_EXPAND_SZ` while accepting empty `REG_SZ`.
    decode_reg_string(&value, false)
}

pub(super) fn query(query: &GuiResourceQuery) -> Option<String> {
    for hive in [&HKCU, &HKLM] {
        if let Ok(key) = hive.open_subkey(r"SOFTWARE\GNU\Emacs") {
            if let Some(value) = string(&key, &query.name).or_else(|| string(&key, &query.class)) {
                return Some(value);
            }
        }
    }
    super::windows_contract::system_default_resource(&query.name).map(str::to_owned)
}

/// Read Win32 logical system colors from `Control Panel\Colors`, matching GNU
/// `add_system_logical_colors_to_map` (`src/w32fns.c:883-927` at `a360712c9d`,
/// **UNATTESTED** against a Windows GNU Emacs 31.1 binary):
/// - Open `HKCU\Control Panel\Colors`, falling back to `HKLM\Control Panel\Colors`
///   only when opening `HKCU` fails; never calls `GetSysColor`.
/// - Stop enumeration at the first non-success error or any value >= 64 bytes
///   (matching `while (RegEnumValueA(..., color_buffer[64], ...) == ERROR_SUCCESS)`,
///   where `winreg::enum_values` would otherwise grow its buffer on `ERROR_MORE_DATA`).
/// - Do not filter out `REG_EXPAND_SZ` (GNU passes `NULL` for `lpType`).
pub(super) fn read_system_logical_colors() -> Vec<(String, (u8, u8, u8))> {
    let key = HKCU
        .open_subkey(r"Control Panel\Colors")
        .or_else(|_| HKLM.open_subkey(r"Control Panel\Colors"));
    let Ok(key) = key else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in key.enum_values() {
        let Ok((name, raw_value)) = item else {
            break;
        };
        let Some(text) = decode_reg_string(&raw_value, true) else {
            continue;
        };
        if text.len() >= 64 {
            break;
        }
        if let Some(entry) = super::windows_contract::system_logical_color_entry(&name, &text) {
            entries.push(entry);
        }
    }
    entries
}
