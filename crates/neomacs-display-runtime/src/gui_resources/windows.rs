use neovm_core::emacs_core::display_host::GuiResourceQuery;
use winreg::{HKCU, HKLM, RegKey, RegValue, enums::REG_SZ, types::FromRegValue};

fn decode_reg_sz(value: &RegValue) -> Option<String> {
    // The general crate conversion also accepts expanded and multi strings;
    // GNU resources accept only REG_SZ, including a valid empty string.
    if value.vtype != REG_SZ || value.bytes.len() % 2 != 0 {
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
    decode_reg_sz(&value)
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
/// `add_system_logical_colors_to_map` (`src/w32fns.c:883-927`): open
/// `HKCU\Control Panel\Colors`, falling back to `HKLM\Control Panel\Colors`
/// only when opening `HKCU` fails; never calls `GetSysColor`.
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
            continue;
        };
        let Some(text) = decode_reg_sz(&raw_value) else {
            continue;
        };
        if let Some(entry) = super::windows_contract::system_logical_color_entry(&name, &text) {
            entries.push(entry);
        }
    }
    entries
}
