//! Hiding the system menu bar and the Dock while Neomacs is the active
//! application (`ns-auto-hide-menu-bar`, GNU `ns_update_auto_hide_menu_bar`,
//! `src/nsterm.m:1033`). macOS shows them again when the pointer reaches the
//! edge of the screen.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationPresentationOptions, NSScreen};
use objc2_foundation::{NSPoint, NSRect};

use crate::render_thread::frame_windows::GuiFrameWindowManager;

/// What AppKit was last asked to do with the menu bar and the Dock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MenuBarVisibility {
    #[default]
    Shown,
    AutoHidden,
}

impl MenuBarVisibility {
    pub(crate) const fn from_auto_hide(auto_hide: bool) -> Self {
        if auto_hide {
            Self::AutoHidden
        } else {
            Self::Shown
        }
    }

    fn presentation_options(self) -> NSApplicationPresentationOptions {
        match self {
            Self::Shown => NSApplicationPresentationOptions::Default,
            Self::AutoHidden => {
                NSApplicationPresentationOptions::AutoHideMenuBar
                    | NSApplicationPresentationOptions::AutoHideDock
            }
        }
    }

    /// Bring AppKit from this state to WANTED, unless the application is
    /// inactive: AppKit accepts presentation options only from the active one.
    /// The next frame or activation tries again.
    pub(crate) fn update(&mut self, wanted: Self, windows: &GuiFrameWindowManager) {
        if *self == wanted {
            return;
        }
        // Unit tests drive the render thread from other threads.
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        if !app.isActive() {
            return;
        }
        app.setPresentationOptions(wanted.presentation_options());
        *self = wanted;
        if wanted == Self::Shown {
            move_frames_below_menu_bar(windows, mtm);
        }
    }
}

/// GNU `ns_constrain_all_frames` (`src/nsterm.m:1001`).
fn move_frames_below_menu_bar(windows: &GuiFrameWindowManager, mtm: MainThreadMarker) {
    let screens: Vec<ScreenEdges> = NSScreen::screens(mtm)
        .iter()
        .map(|screen| ScreenEdges {
            frame: screen.frame(),
            visible_top: top(screen.visibleFrame()),
        })
        .collect();
    windows.for_each_top_level_window(|state| {
        let Some(window) = state
            .window()
            .filter(|window| window.fullscreen().is_none())
            .and_then(|window| crate::window_icon::macos_ns_window(window.as_ref(), mtm))
        else {
            return;
        };
        let frame = window.frame();
        if let Some(y) = origin_below_menu_bar(frame, &screens) {
            window.setFrameOrigin(NSPoint::new(frame.origin.x, y));
        }
    });
}

#[derive(Clone, Copy, Debug)]
struct ScreenEdges {
    frame: NSRect,
    /// The top of the part the menu bar leaves free.
    visible_top: f64,
}

fn top(rect: NSRect) -> f64 {
    rect.origin.y + rect.size.height
}

fn intersects(a: NSRect, b: NSRect) -> bool {
    a.origin.x < b.origin.x + b.size.width
        && b.origin.x < a.origin.x + a.size.width
        && a.origin.y < top(b)
        && b.origin.y < top(a)
}

/// The vertical origin that puts FRAME under the menu bar, or `None` when it
/// already is: GNU `constrain_frame_rect` (`src/nsterm.m:893`). The menu bar is
/// taken to be at the top of the area made of every screen FRAME touches.
fn origin_below_menu_bar(frame: NSRect, screens: &[ScreenEdges]) -> Option<f64> {
    let touched = || {
        screens
            .iter()
            .filter(|screen| intersects(frame, screen.frame))
    };
    let area_top = touched().map(|screen| top(screen.frame)).reduce(f64::max)?;
    let menu_bar_height = touched()
        .map(|screen| top(screen.frame) - screen.visible_top)
        .fold(0.0, f64::max);
    let excess = top(frame) - (area_top - menu_bar_height);
    (excess > 0.0).then_some(frame.origin.y - excess)
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSSize;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    fn main_screen() -> ScreenEdges {
        ScreenEdges {
            frame: rect(0.0, 0.0, 1440.0, 900.0),
            visible_top: 875.0,
        }
    }

    #[test]
    fn hiding_the_menu_bar_hides_the_dock_with_it() {
        let hidden = MenuBarVisibility::from_auto_hide(true).presentation_options();
        assert!(hidden.contains(NSApplicationPresentationOptions::AutoHideMenuBar));
        assert!(hidden.contains(NSApplicationPresentationOptions::AutoHideDock));
        assert!(
            MenuBarVisibility::from_auto_hide(false)
                .presentation_options()
                .is_empty()
        );
    }

    #[test]
    fn a_frame_over_the_returning_menu_bar_moves_down_to_its_edge() {
        let screens = [main_screen()];
        assert_eq!(
            origin_below_menu_bar(rect(10.0, 320.0, 800.0, 600.0), &screens),
            Some(275.0)
        );
        assert_eq!(
            origin_below_menu_bar(rect(10.0, 275.0, 800.0, 600.0), &screens),
            None
        );
    }

    #[test]
    fn a_frame_on_no_screen_stays_where_it_is() {
        assert_eq!(
            origin_below_menu_bar(rect(5000.0, 850.0, 800.0, 600.0), &[main_screen()]),
            None
        );
    }

    #[test]
    fn only_the_screens_a_frame_touches_count() {
        let above = ScreenEdges {
            frame: rect(0.0, 900.0, 1440.0, 900.0),
            visible_top: 1775.0,
        };
        assert_eq!(
            origin_below_menu_bar(rect(10.0, 275.0, 800.0, 600.0), &[main_screen(), above]),
            None
        );
    }
}
