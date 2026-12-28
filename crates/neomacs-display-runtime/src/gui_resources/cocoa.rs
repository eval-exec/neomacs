use objc2::{
    msg_send,
    rc::{Retained, autoreleasepool},
};
use objc2_app_kit::{NSAppKitVersionNumber, NSColorList, NSColorSpace};
use objc2_core_foundation::CGFloat;
use objc2_foundation::{NSString, NSUserDefaults};

pub(super) fn read_ns_color_list_entries() -> Vec<neomacs_display_protocol::NsColorEntry> {
    autoreleasepool(|_| {
        let srgb = NSColorSpace::sRGBColorSpace();
        let lists = NSColorList::availableColorLists();
        let mut out = Vec::new();
        // Use index access rather than `NSFastEnumeration` (`lists.iter()` /
        // `keys.iter()`): calling `colorWithKey:` on a lazily-loaded
        // `NSColorList` mutates its internal key table, tripping
        // `objc2_foundation::iter::mutation_detected`.
        let list_count = lists.count();
        for list_idx in 0..list_count {
            let list = lists.objectAtIndex(list_idx);
            let keys = list.allKeys();
            let key_count = keys.count();
            for key_idx in 0..key_count {
                let key = keys.objectAtIndex(key_idx);
                let Some(color) = list.colorWithKey(&key) else {
                    continue;
                };
                let Some(converted) = color.colorUsingColorSpace(&srgb) else {
                    continue;
                };
                let mut r: CGFloat = 0.0;
                let mut g: CGFloat = 0.0;
                let mut b: CGFloat = 0.0;
                let mut a: CGFloat = 0.0;
                // SAFETY: `converted` is in `NSColorSpace::sRGBColorSpace()` (an
                // RGB color space), and all four out-pointers are valid stack
                // locals.
                unsafe {
                    converted.getRed_green_blue_alpha(&mut r, &mut g, &mut b, &mut a);
                }
                let xw_rgb16 = (
                    (r * 65535.0).round_ties_even().clamp(0.0, 65535.0) as u16,
                    (g * 65535.0).round_ties_even().clamp(0.0, 65535.0) as u16,
                    (b * 65535.0).round_ties_even().clamp(0.0, 65535.0) as u16,
                );
                let defined_rgb16 = (
                    (r * 65535.0).clamp(0.0, 65535.0) as u16,
                    (g * 65535.0).clamp(0.0, 65535.0) as u16,
                    (b * 65535.0).clamp(0.0, 65535.0) as u16,
                );
                out.push(neomacs_display_protocol::NsColorEntry {
                    name: key.to_string(),
                    xw_rgb16,
                    defined_rgb16,
                });
            }
        }
        out
    })
}

pub(super) fn set(key: &str, value: Option<&str>) {
    autoreleasepool(|_| {
        let defaults = NSUserDefaults::standardUserDefaults();
        let key = NSString::from_str(key);
        if let Some(value) = value {
            let value = NSString::from_str(value);
            // SAFETY: NSString is a supported UserDefaults property-list value.
            unsafe {
                defaults.setObject_forKey(Some(&value), &key);
            }
        } else {
            defaults.removeObjectForKey(&key);
        }
    });
}

pub(super) fn get(key: &str) -> Option<String> {
    autoreleasepool(|_| {
        let defaults = NSUserDefaults::standardUserDefaults();
        let object = defaults.objectForKey(&NSString::from_str(key))?;
        // GNU formats the object with %@ rather than requiring a string.
        // SAFETY: UserDefaults contains property-list objects, all of which
        // implement NSObject's description returning an autoreleased NSString.
        let description: Retained<NSString> = unsafe { msg_send![&*object, description] };
        Some(description.to_string())
    })
}

/// Read macOS AppKit's release version (`NSAppKitVersionNumber`) for GNU's
/// NS `x-server-version` (`src/nsfns.m:1970-1982`).
pub(super) fn app_kit_version() -> i64 {
    // SAFETY: AppKit defines this constant symbol and never mutates it.
    let version = unsafe { NSAppKitVersionNumber };
    version as i64
}

#[cfg(test)]
mod tests {
    use super::app_kit_version;

    #[test]
    fn app_kit_version_exceeds_macos_10_7_baseline() {
        assert!(app_kit_version() > 1138, "AppKit 1138 is macOS 10.7");
    }
}
