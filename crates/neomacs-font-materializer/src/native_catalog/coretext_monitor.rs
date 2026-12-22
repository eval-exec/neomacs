//! CoreText registration-change monitor.
//!
//! GNU Emacs's `macfont_init_font_change_handler` (src/macfont.m) observes
//! `kCTFontManagerRegisteredFontsChangedNotification` on the local center.
//! Apple documents that process-scope changes arrive there and session- and
//! user-scope changes, such as a font installed with Font Book, arrive on the
//! distributed center, so this monitor observes both. CoreFoundation delivers
//! them on the main thread's run loop. The callback only advances the change
//! counter; every cache and object ownership change stays with the observers.

use std::ffi::c_void;

use objc2_core_foundation::{
    CFDictionary, CFNotificationCenter, CFNotificationName, CFNotificationSuspensionBehavior,
    CFRetained,
};
use objc2_core_text::kCTFontManagerRegisteredFontsChangedNotification;

use super::FontCatalogChangeCounter;

/// Owns the two notification registrations. Dropping the monitor removes
/// them.
pub(crate) struct Monitor {
    changes: &'static FontCatalogChangeCounter,
}

fn centers() -> impl Iterator<Item = CFRetained<CFNotificationCenter>> {
    [
        CFNotificationCenter::local_center(),
        CFNotificationCenter::distributed_center(),
    ]
    .into_iter()
    .flatten()
}

/// The registration key, which is also the callback's way back to its
/// counter.
fn observer_key(changes: &'static FontCatalogChangeCounter) -> *const c_void {
    std::ptr::from_ref(changes).cast()
}

unsafe extern "C-unwind" fn font_catalog_changed(
    _center: *mut CFNotificationCenter,
    observer: *mut c_void,
    _name: *const CFNotificationName,
    _object: *const c_void,
    _user_info: *const CFDictionary,
) {
    // SAFETY: every registration passes `observer_key` of a
    // `&'static FontCatalogChangeCounter`, which outlives the registration.
    let changes = unsafe { &*observer.cast_const().cast::<FontCatalogChangeCounter>() };
    changes.mark_changed();
}

impl Monitor {
    pub(crate) fn start(changes: &'static FontCatalogChangeCounter) -> Self {
        for center in centers() {
            // SAFETY: the observer key names static storage that the callback
            // only reads as a counter. Both centers are CoreFoundation
            // singletons, and `Drop` removes the registrations.
            unsafe {
                center.add_observer(
                    observer_key(changes),
                    Some(font_catalog_changed),
                    Some(kCTFontManagerRegisteredFontsChangedNotification),
                    std::ptr::null(),
                    CFNotificationSuspensionBehavior::Coalesce,
                );
            }
        }
        Self { changes }
    }

    /// CoreText answers every query from the live registry, so there is
    /// nothing to rebuild: publish the change and let observers drop their
    /// caches.
    pub(crate) fn refresh(&self) {
        self.changes.mark_changed();
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        for center in centers() {
            // SAFETY: removes exactly the registrations `start` made under
            // this key.
            unsafe { center.remove_every_observer(observer_key(self.changes)) };
        }
    }
}
