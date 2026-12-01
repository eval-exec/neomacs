//! R2 World slot rows: one install, an owned short-borrow clone, and a typed
//! downcast. The slot is type-erased, so the concrete type comes only from
//! the single frontend install site.

use super::*;
use crate::emacs_core::eval::{Context, ThreadingMode};
use std::any::Any;
use std::rc::Rc;

#[derive(Debug, PartialEq)]
struct FakeAuthority(u32);

#[test]
fn display_authority_is_installed_once_and_cloned_short() {
    let ctx = Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let first: Rc<dyn Any> = Rc::new(FakeAuthority(7));
    ctx.install_display_authority(first.clone())
        .expect("the first install succeeds");

    let handle = ctx.display_authority().expect("the installed handle");
    let typed = handle
        .clone()
        .downcast::<FakeAuthority>()
        .expect("the typed authority");
    assert_eq!(*typed, FakeAuthority(7));

    // The accessor returns an owned clone; the World borrow is gone, so a
    // second lookup is independent and points at the same allocation.
    let again = ctx.display_authority().expect("a second short clone");
    assert!(Rc::ptr_eq(&handle, &again));

    assert!(matches!(
        ctx.install_display_authority(Rc::new(FakeAuthority(8))),
        Err(DisplayAuthorityError::AlreadyInstalled)
    ));
    // The failed second install did not replace the stored authority.
    assert_eq!(
        *ctx.display_authority()
            .unwrap()
            .downcast::<FakeAuthority>()
            .unwrap(),
        FakeAuthority(7)
    );
}

#[test]
fn display_authority_is_absent_before_install() {
    let ctx = Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    assert!(ctx.display_authority().is_none());
}
