//! The system font panel for `x-select-font` (GNU `-[EmacsView showFontPanel]`,
//! `src/nsterm.m:7113`).
//!
//! The panel is an ordinary window with OK and Cancel buttons added to it. The
//! render thread keeps running while it is open; only the evaluator waits.

use std::cell::RefCell;

use crossbeam_channel::Sender;
use neomacs_display_protocol::{NsFontChoice, NsFontRequest};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSButton, NSFont, NSFontDescriptorSymbolicTraits, NSFontDescriptorTraitKey, NSFontManager,
    NSFontPanel, NSFontSlantTrait, NSFontTraitMask, NSFontTraitsAttribute, NSFontWeightTrait,
    NSFontWidthTrait, NSView, NSWindowWillCloseNotification,
};
use objc2_foundation::{
    NSDictionary, NSNotification, NSNotificationCenter, NSNumber, NSObject, NSPoint, NSRect,
    NSSize, NSString, ns_string,
};

/// The answer for the waiting evaluator; `None` when the user cancels.
pub(crate) type FontReply = Sender<Option<NsFontChoice>>;

struct Selection {
    /// The frame's font, which the panel's changes start from.
    current: Retained<NSFont>,
    chosen: Option<Retained<NSFont>>,
    reply: FontReply,
}

define_class!(
    // SAFETY:
    // - `NSObject` has no subclassing requirements.
    // - `FontPanelTarget` is main-thread-only and does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RefCell<Option<Selection>>]
    struct FontPanelTarget;

    // SAFETY: `NSObject` implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for FontPanelTarget {}

    impl FontPanelTarget {
        // SAFETY: `NSFontManager` sends this action with itself as the sender.
        #[unsafe(method(changeFont:))]
        fn change_font(&self, manager: &NSFontManager) {
            if let Some(selection) = self.ivars().borrow_mut().as_mut() {
                selection.chosen = Some(manager.convertFont(&selection.current));
            }
        }

        // SAFETY: a button action takes its sender.
        #[unsafe(method(selectFont:))]
        fn select_font(&self, _sender: Option<&AnyObject>) {
            self.finish(|selection| Some(selection.chosen.as_ref().unwrap_or(&selection.current)));
        }

        // SAFETY: as above.
        #[unsafe(method(cancelFont:))]
        fn cancel_font(&self, _sender: Option<&AnyObject>) {
            self.finish(|_| None);
        }

        // SAFETY: a notification method takes the notification.
        #[unsafe(method(panelWillClose:))]
        fn panel_will_close(&self, _notification: &NSNotification) {
            self.finish(|_| None);
        }
    }
);

impl FontPanelTarget {
    /// Hide the panel and answer the evaluator, once per request.
    fn finish(&self, font: impl FnOnce(&Selection) -> Option<&Retained<NSFont>>) {
        let Some(selection) = self.ivars().borrow_mut().take() else {
            return;
        };
        let _ = selection
            .reply
            .send(font(&selection).map(|font| describe(font)));
        let manager = NSFontManager::sharedFontManager(self.mtm());
        // SAFETY: nil restores the responder chain as the target.
        unsafe { manager.setTarget(None) };
        if let Some(panel) = manager.fontPanel(false) {
            panel.setIsVisible(false);
        }
    }
}

/// The font panel and what it reports to.
#[derive(Default)]
pub(crate) struct MacosFontPanel {
    target: Option<Retained<FontPanelTarget>>,
}

impl MacosFontPanel {
    /// Show the panel with REQUEST's font selected.
    pub(crate) fn open(&mut self, request: &NsFontRequest, reply: FontReply) {
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("Font panel request was not on the AppKit main thread");
            let _ = reply.send(None);
            return;
        };
        let manager = NSFontManager::sharedFontManager(mtm);
        let Some(panel) = manager.fontPanel(true) else {
            let _ = reply.send(None);
            return;
        };
        let target = self.target.get_or_insert_with(|| new_target(&panel, mtm));
        let current = frame_font(&manager, request);
        target.finish(|_| None);
        manager.setSelectedFont_isMultiple(&current, false);
        *target.ivars().borrow_mut() = Some(Selection {
            current,
            chosen: None,
            reply,
        });
        // SAFETY: the target implements `changeFont:`, and `self` keeps it.
        unsafe {
            manager.setTarget(Some(target));
            manager.orderFrontFontPanel(None);
        }
    }
}

fn new_target(panel: &NSFontPanel, mtm: MainThreadMarker) -> Retained<FontPanelTarget> {
    let target = FontPanelTarget::alloc(mtm).set_ivars(RefCell::new(None));
    // SAFETY: the designated `NSObject` initializer, after the ivars.
    let target: Retained<FontPanelTarget> = unsafe { msg_send![super(target), init] };
    panel.setAccessoryView(Some(&buttons(&target, mtm)));
    // SAFETY: the selector takes the notification, and the target lives as long
    // as the application.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &target,
            sel!(panelWillClose:),
            Some(NSWindowWillCloseNotification),
            Some(panel),
        );
    }
    target
}

/// OK and Cancel, as in GNU `ns_create_font_panel_buttons`
/// (`src/nsterm.m:6965`).
fn buttons(target: &FontPanelTarget, mtm: MainThreadMarker) -> Retained<NSView> {
    // SAFETY: the target implements both actions with a sender argument.
    let (ok, cancel) = unsafe {
        (
            NSButton::buttonWithTitle_target_action(
                ns_string!("OK"),
                Some(target),
                Some(sel!(selectFont:)),
                mtm,
            ),
            NSButton::buttonWithTitle_target_action(
                ns_string!("Cancel"),
                Some(target),
                Some(sel!(cancelFont:)),
                mtm,
            ),
        )
    };
    let size = cancel.frame().size;
    ok.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), size));
    cancel.setFrame(NSRect::new(NSPoint::new(size.width, 0.0), size));
    let view = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(size.width * 2.0, size.height),
        ),
    );
    view.addSubview(&ok);
    view.addSubview(&cancel);
    view
}

fn frame_font(manager: &NSFontManager, request: &NsFontRequest) -> Retained<NSFont> {
    // Do not set `BoldFontMask`: AppKit ignores the numeric `weight` parameter
    // whenever `BoldFontMask` is present, which would collapse `SemiBold`,
    // `ExtraBold`, `Black`, and `UltraHeavy` onto `Bold`.
    let base_traits = if request.slant.is_slanted() {
        NSFontTraitMask::ItalicFontMask
    } else {
        NSFontTraitMask::empty()
    };
    let width_traits = if request.width.is_condensed() {
        NSFontTraitMask::CondensedFontMask
    } else if request.width.is_expanded() {
        NSFontTraitMask::ExpandedFontMask
    } else {
        NSFontTraitMask::empty()
    };
    let family = NSString::from_str(&request.family);
    let weight = request.weight.appkit_manager_weight();
    manager
        .fontWithFamily_traits_weight_size(
            &family,
            base_traits | width_traits,
            weight,
            request.size,
        )
        .or_else(|| {
            // If a family lacks the requested condensed/expanded width, drop
            // only width traits first so slant (italic/oblique) survives.
            (!width_traits.is_empty()).then(|| {
                manager.fontWithFamily_traits_weight_size(
                    &family,
                    base_traits,
                    weight,
                    request.size,
                )
            })?
        })
        .or_else(|| {
            // Finally drop slant while still preserving the requested numeric weight.
            (!base_traits.is_empty()).then(|| {
                manager.fontWithFamily_traits_weight_size(
                    &family,
                    NSFontTraitMask::empty(),
                    weight,
                    request.size,
                )
            })?
        })
        .or_else(|| NSFont::userFixedPitchFontOfSize(request.size))
        .unwrap_or_else(|| NSFont::systemFontOfSize(request.size))
}

/// What GNU `ns_font_desc_to_font_spec` (`src/nsterm.m:6888`) reads of a font.
fn describe(font: &NSFont) -> NsFontChoice {
    let descriptor = font.fontDescriptor();
    let symbolic = descriptor.symbolicTraits();
    // SAFETY: AppKit defines the key.
    let traits = descriptor
        .objectForKey(unsafe { NSFontTraitsAttribute })
        .and_then(|traits| traits.downcast::<NSDictionary>().ok());
    let value = |key: &NSFontDescriptorTraitKey| {
        traits
            .as_ref()?
            .objectForKey(key)?
            .downcast::<NSNumber>()
            .ok()
            .map(|value| value.as_f32())
    };
    // SAFETY: AppKit defines the keys.
    let (weight, slant, width) = unsafe {
        (
            value(NSFontWeightTrait),
            value(NSFontSlantTrait),
            value(NSFontWidthTrait),
        )
    };
    NsFontChoice {
        family: font.familyName().map(|family| family.to_string()),
        size: font.pointSize(),
        bold: symbolic.contains(NSFontDescriptorSymbolicTraits::TraitBold),
        italic: symbolic.contains(NSFontDescriptorSymbolicTraits::TraitItalic),
        condensed: symbolic.contains(NSFontDescriptorSymbolicTraits::TraitCondensed),
        expanded: symbolic.contains(NSFontDescriptorSymbolicTraits::TraitExpanded),
        weight,
        slant,
        width,
    }
}
