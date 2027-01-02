//! macOS monitor enumeration and screen-parameter change observation.
//!
//! GNU Emacs `Fns_display_monitor_attributes_list` (`src/nsfns.m:2754-2845`)
//! enumerates `[NSScreen screens]`, flips Y from AppKit's bottom-left origin
//! using the primary display's height, reads `visibleFrame` for `workarea`,
//! queries `CGDisplayScreenSize` for `mm-size`, and uses `localizedName` with
//! a `%ux%u@%d,%d` fallback.
//!
//! Using `NSScreen::screens` rather than winit's `available_monitors()` (which
//! calls `CGGetActiveDisplayList`) avoids returning an empty monitor list when
//! the display is asleep/locked or virtual-only while still online.

use crate::thread_comm::MonitorInfo;

/// Raw AppKit `NSScreen` geometry in Cocoa bottom-left points.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AppKitScreenMetrics {
    /// `[origin.x, origin.y, size.width, size.height]` from `[screen frame]`.
    pub frame: [f64; 4],
    /// `[origin.x, origin.y, size.width, size.height]` from `[screen visibleFrame]`.
    pub visible_frame: [f64; 4],
    /// `[screen backingScaleFactor]`.
    pub scale_factor: f64,
    /// `(int) CGDisplayScreenSize(display_id).width`.
    pub mm_width: i32,
    /// `(int) CGDisplayScreenSize(display_id).height`.
    pub mm_height: i32,
    /// `[screen localizedName]` when non-empty.
    pub localized_name: Option<String>,
}

/// Convert AppKit `[NSScreen screens]` metrics into Neomacs [`MonitorInfo`]
/// entries matching GNU `nsfns.m:2773-2841`.
///
/// Coordinates are stored scaled by `scale` (physical pixels) so the shared
/// macOS point conversion (`desktop.rs::monitor_rect_in_display_pixels` and
/// `DesktopExtent::from_monitors`) divides by `scale` to recover exact macOS
/// points for both `display-monitor-attributes-list` and `display-pixel-*`.
pub(crate) fn monitors_from_appkit_screens(screens: &[AppKitScreenMetrics]) -> Vec<MonitorInfo> {
    let Some(primary) = screens.first() else {
        return Vec::new();
    };
    let primary_height = primary.frame[3];
    let mut out = Vec::with_capacity(screens.len());
    for screen in screens {
        let scale = if screen.scale_factor.is_finite() && screen.scale_factor > 0.0 {
            screen.scale_factor
        } else {
            1.0
        };
        let [fx, fy, fw, fh] = screen.frame;
        let [vx, vy, vw, vh] = screen.visible_frame;

        // GNU `src/nsfns.m:2793-2802`: flip Y using `primary_display_height - NSMaxY(rect)`.
        let geom_x_pt = fx as i32;
        let geom_y_pt = (primary_height - (fy + fh)) as i32;
        let geom_w_pt = fw.max(0.0) as i32;
        let geom_h_pt = fh.max(0.0) as i32;

        let work_x_pt = vx as i32;
        let work_y_pt = (primary_height - (vy + vh)) as i32;
        let work_w_pt = vw.max(0.0) as i32;
        let work_h_pt = vh.max(0.0) as i32;

        let name = screen
            .localized_name
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{work_w_pt}x{work_h_pt}@{work_x_pt},{work_y_pt}"));

        let scale_pt = |pt: i32| (f64::from(pt) * scale).round() as i32;
        out.push(MonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::new(out.len() as u64),
            x: scale_pt(geom_x_pt),
            y: scale_pt(geom_y_pt),
            width: scale_pt(geom_w_pt),
            height: scale_pt(geom_h_pt),
            workarea: Some([
                scale_pt(work_x_pt),
                scale_pt(work_y_pt),
                scale_pt(work_w_pt),
                scale_pt(work_h_pt),
            ]),
            scale,
            width_mm: screen.mm_width.max(0),
            height_mm: screen.mm_height.max(0),
            name: Some(name),
        });
    }
    out
}

#[cfg(target_os = "macos")]
mod native {
    use super::{AppKitScreenMetrics, monitors_from_appkit_screens};
    use crate::thread_comm::MonitorInfo;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{NSApplicationDidChangeScreenParametersNotification, NSScreen};
    use objc2_foundation::{NSNotificationCenter, NSNumber, NSObject, NSObjectProtocol, ns_string};
    use winit::event_loop::EventLoopProxy;

    fn screen_display_id(screen: &NSScreen) -> Option<u32> {
        objc2::rc::autoreleasepool(|_| {
            let desc = screen.deviceDescription();
            let key = ns_string!("NSScreenNumber");
            let obj = desc.objectForKey(key)?;
            let number = obj.downcast::<NSNumber>().ok()?;
            Some(number.as_u32())
        })
    }

    pub(in crate::render_thread) fn collect_macos_monitors() -> Vec<MonitorInfo> {
        let Some(mtm) = MainThreadMarker::new() else {
            return Vec::new();
        };
        objc2::rc::autoreleasepool(|_| {
            let screens = NSScreen::screens(mtm);
            let mut raw = Vec::with_capacity(screens.len());
            for screen in screens.iter() {
                let fr = screen.frame();
                let vfr = screen.visibleFrame();
                let scale_factor = screen.backingScaleFactor();
                let (mm_width, mm_height) = screen_display_id(&screen)
                    .and_then(|display_id| {
                        crate::render_thread::lifecycle::query_monitor_mm_by_native_id(u64::from(
                            display_id,
                        ))
                    })
                    .unwrap_or((0, 0));
                let localized_name = if screen.respondsToSelector(sel!(localizedName)) {
                    Some(screen.localizedName().to_string())
                } else {
                    None
                };
                raw.push(AppKitScreenMetrics {
                    frame: [fr.origin.x, fr.origin.y, fr.size.width, fr.size.height],
                    visible_frame: [vfr.origin.x, vfr.origin.y, vfr.size.width, vfr.size.height],
                    scale_factor,
                    mm_width,
                    mm_height,
                    localized_name,
                });
            }
            monitors_from_appkit_screens(&raw)
        })
    }

    struct ScreenObserverIvars {
        proxy: EventLoopProxy,
        dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "NeomacsScreenParametersObserver"]
        #[ivars = ScreenObserverIvars]
        struct ScreenParametersObserver;

        impl ScreenParametersObserver {
            #[unsafe(method(screenParametersChanged:))]
            fn screen_parameters_changed(&self, _notification: *const AnyObject) {
                self.ivars()
                    .dirty
                    .store(true, std::sync::atomic::Ordering::Release);
                self.ivars().proxy.wake_up();
            }
        }
    );

    impl ScreenParametersObserver {
        fn new(
            mtm: MainThreadMarker,
            proxy: EventLoopProxy,
            dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
        ) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(ScreenObserverIvars { proxy, dirty });
            // SAFETY: NSObject::init on freshly allocated subclass instance.
            unsafe { msg_send![super(this), init] }
        }
    }

    /// Owned RAII handle for the AppKit `NSApplicationDidChangeScreenParametersNotification`
    /// observer. Unregisters itself from `NSNotificationCenter` on drop.
    pub(in crate::render_thread) struct ScreenParametersObserverHandle {
        observer: Retained<ScreenParametersObserver>,
    }

    impl Drop for ScreenParametersObserverHandle {
        fn drop(&mut self) {
            let center = NSNotificationCenter::defaultCenter();
            // SAFETY: `self.observer` was registered in
            // `install_screen_parameters_observer` and remains live until this
            // drop completes.
            unsafe {
                center.removeObserver(&self.observer);
            }
        }
    }

    /// Register a main-thread AppKit notification observer so monitor plug/unplug,
    /// resolution changes, or Dock/menu-bar workarea adjustments mark `dirty`,
    /// wake the winit event loop immediately, and republish the monitor snapshot.
    pub(in crate::render_thread) fn install_screen_parameters_observer(
        proxy: EventLoopProxy,
        dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Option<ScreenParametersObserverHandle> {
        let mtm = MainThreadMarker::new()?;
        let observer = ScreenParametersObserver::new(mtm, proxy, dirty);
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: `observer` implements `screenParametersChanged:` and is
        // unregistered by `ScreenParametersObserverHandle::drop`.
        unsafe {
            center.addObserver_selector_name_object(
                &observer,
                sel!(screenParametersChanged:),
                Some(NSApplicationDidChangeScreenParametersNotification),
                None,
            );
        }
        Some(ScreenParametersObserverHandle { observer })
    }
}

#[cfg(target_os = "macos")]
pub(super) use native::{
    ScreenParametersObserverHandle, collect_macos_monitors, install_screen_parameters_observer,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appkit_screens_flip_y_preserve_workarea_mm_and_multi_monitor_offsets() {
        // Primary Retina display matching macmini U2790R3B (30pt menu bar at top,
        // 90pt Dock at bottom), plus a non-Retina left monitor and an upper Retina monitor.
        let screens = vec![
            AppKitScreenMetrics {
                frame: [0.0, 0.0, 1920.0, 1080.0],
                visible_frame: [0.0, 90.0, 1920.0, 960.0],
                scale_factor: 2.0,
                mm_width: 598,
                mm_height: 340,
                localized_name: Some("U2790R3B".to_string()),
            },
            AppKitScreenMetrics {
                frame: [-1440.0, 0.0, 1440.0, 900.0],
                visible_frame: [-1440.0, 0.0, 1440.0, 875.0],
                scale_factor: 1.0,
                mm_width: 331,
                mm_height: 207,
                localized_name: Some("".to_string()),
            },
            AppKitScreenMetrics {
                frame: [0.0, 1080.0, 1920.0, 1080.0],
                visible_frame: [0.0, 1080.0, 1920.0, 1055.0],
                scale_factor: 2.0,
                mm_width: 600,
                mm_height: 340,
                localized_name: None,
            },
        ];

        let monitors = monitors_from_appkit_screens(&screens);
        assert_eq!(monitors.len(), 3);

        // Primary display (scaled 2x; dividing by scale 2.0 yields geometry (0 0 1920 1080)
        // and workarea (0 30 1920 960), matching GNU nsfns.m:2793-2802).
        assert_eq!(monitors[0].x, 0);
        assert_eq!(monitors[0].y, 0);
        assert_eq!(monitors[0].width, 3840);
        assert_eq!(monitors[0].height, 2160);
        assert_eq!(monitors[0].workarea, Some([0, 60, 3840, 1920]));
        assert_eq!(monitors[0].scale, 2.0);
        assert_eq!((monitors[0].width_mm, monitors[0].height_mm), (598, 340));
        assert_eq!(monitors[0].name.as_deref(), Some("U2790R3B"));

        // Left display (1x): y = 1080 - (0 + 900) = 180; work_y = 1080 - (0 + 875) = 205;
        // empty localizedName falls back to "%ux%u@%d,%d".
        assert_eq!(monitors[1].x, -1440);
        assert_eq!(monitors[1].y, 180);
        assert_eq!(monitors[1].width, 1440);
        assert_eq!(monitors[1].height, 900);
        assert_eq!(monitors[1].workarea, Some([-1440, 205, 1440, 875]));
        assert_eq!(monitors[1].name.as_deref(), Some("1440x875@-1440,205"));

        // Upper display (2x): y = 1080 - (1080 + 1080) = -1080 -> -2160px;
        // work_y = 1080 - (1080 + 1055) = -1055 -> -2110px.
        assert_eq!(monitors[2].x, 0);
        assert_eq!(monitors[2].y, -2160);
        assert_eq!(monitors[2].width, 3840);
        assert_eq!(monitors[2].height, 2160);
        assert_eq!(monitors[2].workarea, Some([0, -2110, 3840, 2110]));
        assert_eq!(monitors[2].name.as_deref(), Some("1920x1055@0,-1055"));

        assert!(monitors_from_appkit_screens(&[]).is_empty());
    }
}
