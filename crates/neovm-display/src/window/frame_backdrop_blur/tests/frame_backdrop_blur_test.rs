use super::*;
use neomacs_display_protocol::{
    BackdropBlurParamValue, BlurRadius, FrameBackdropBlurOverride, NonZeroBlurRadius,
    OsBackdropMaterial,
};
use neovm_value::display_vocab::NeomacsFrameParam;
use neovm_value::value::Value;

#[test]
fn parse_backdrop_blur_accepts_valid_forms_and_rejects_invalid() {
    crate::test_utils::init_test_tracing();

    assert_eq!(
        parse_backdrop_blur(Value::NIL).unwrap(),
        BackdropBlurParamValue::Inherit
    );
    assert_eq!(
        parse_backdrop_blur(Value::T).unwrap(),
        BackdropBlurParamValue::Enabled {
            radius: None,
            os_material: None,
        }
    );
    assert_eq!(
        parse_backdrop_blur(Value::symbol("auto")).unwrap(),
        BackdropBlurParamValue::Enabled {
            radius: None,
            os_material: None,
        }
    );
    assert_eq!(
        parse_backdrop_blur(Value::symbol("disabled")).unwrap(),
        BackdropBlurParamValue::Disabled
    );
    assert_eq!(
        parse_backdrop_blur(Value::symbol("none")).unwrap(),
        BackdropBlurParamValue::Disabled
    );
    assert_eq!(
        parse_backdrop_blur(Value::fixnum(0)).unwrap(),
        BackdropBlurParamValue::Disabled
    );
    assert_eq!(
        parse_backdrop_blur(Value::fixnum(16)).unwrap(),
        BackdropBlurParamValue::Enabled {
            radius: Some(NonZeroBlurRadius::try_new(16.0).unwrap()),
            os_material: None,
        }
    );
    assert_eq!(
        parse_backdrop_blur(Value::make_float(12.5)).unwrap(),
        BackdropBlurParamValue::Enabled {
            radius: Some(NonZeroBlurRadius::try_new(12.5).unwrap()),
            os_material: None,
        }
    );
    assert_eq!(
        parse_backdrop_blur(Value::symbol("acrylic")).unwrap(),
        BackdropBlurParamValue::Enabled {
            radius: None,
            os_material: Some(OsBackdropMaterial::Acrylic),
        }
    );
    assert_eq!(
        parse_backdrop_blur(Value::symbol("under-window")).unwrap(),
        BackdropBlurParamValue::Enabled {
            radius: None,
            os_material: Some(OsBackdropMaterial::UnderWindow),
        }
    );

    for invalid in [
        Value::fixnum(-1),
        Value::fixnum(129),
        Value::make_float(f64::NAN),
        Value::make_float(f64::INFINITY),
        Value::symbol("frosted-potato"),
        Value::string("acrylic"),
    ] {
        assert!(
            parse_backdrop_blur(invalid).is_err(),
            "expected error for {invalid:?}"
        );
    }
}

#[test]
fn parse_backdrop_blur_radius_validates_range_and_type() {
    crate::test_utils::init_test_tracing();

    assert_eq!(parse_backdrop_blur_radius(Value::NIL).unwrap(), None);
    assert_eq!(
        parse_backdrop_blur_radius(Value::fixnum(0)).unwrap(),
        Some(BlurRadius::ZERO)
    );
    assert_eq!(
        parse_backdrop_blur_radius(Value::fixnum(20)).unwrap(),
        Some(BlurRadius::try_new(20.0).unwrap())
    );
    assert_eq!(
        parse_backdrop_blur_radius(Value::make_float(128.0)).unwrap(),
        Some(BlurRadius::try_new(128.0).unwrap())
    );

    for invalid in [
        Value::fixnum(-2),
        Value::fixnum(129),
        Value::make_float(f64::NAN),
        Value::symbol("auto"),
        Value::T,
    ] {
        assert!(
            parse_backdrop_blur_radius(invalid).is_err(),
            "expected error for {invalid:?}"
        );
    }
}

#[test]
fn frame_recomputes_backdrop_blur_order_independently_on_set_and_remove() {
    crate::test_utils::init_test_tracing();
    use crate::window::{Frame, FrameId, Rect, Window, WindowId};
    use neovm_edit::buffer::BufferId;

    let root = Window::new_leaf(WindowId(1), BufferId(0), Rect::new(0.0, 0.0, 80.0, 60.0));
    let mut frame = Frame::new(
        FrameId(1),
        Value::string("blur"),
        1,
        80,
        60,
        root,
        WindowId(2),
    );
    assert_eq!(frame.backdrop_blur, FrameBackdropBlurOverride::Inherit);

    // Setting radius before enabling gives InheritWithRadius, then upgrades to Enabled.
    frame.set_neomacs_parameter(NeomacsFrameParam::BackdropBlurRadius, Value::fixnum(18));
    assert_eq!(
        frame.backdrop_blur,
        FrameBackdropBlurOverride::InheritWithRadius(NonZeroBlurRadius::try_new(18.0).unwrap())
    );

    frame.set_neomacs_parameter(NeomacsFrameParam::BackdropBlur, Value::T);
    assert_eq!(
        frame.backdrop_blur,
        FrameBackdropBlurOverride::Enabled {
            radius: Some(NonZeroBlurRadius::try_new(18.0).unwrap()),
            os_material: None,
        }
    );

    // Disabling overrides any retained radius parameter.
    frame.set_neomacs_parameter(NeomacsFrameParam::BackdropBlur, Value::symbol("disabled"));
    assert_eq!(frame.backdrop_blur, FrameBackdropBlurOverride::Disabled);

    // Re-enabling recovers the retained radius parameter.
    frame.set_neomacs_parameter(NeomacsFrameParam::BackdropBlur, Value::symbol("mica"));
    assert_eq!(
        frame.backdrop_blur,
        FrameBackdropBlurOverride::Enabled {
            radius: Some(NonZeroBlurRadius::try_new(18.0).unwrap()),
            os_material: Some(OsBackdropMaterial::Mica),
        }
    );

    // Removing radius drops only the radius override, keeping the material.
    frame.remove_parameter(NeomacsFrameParam::BackdropBlurRadius.symbol());
    assert_eq!(
        frame.backdrop_blur,
        FrameBackdropBlurOverride::Enabled {
            radius: None,
            os_material: Some(OsBackdropMaterial::Mica),
        }
    );

    // Setting backdrop-blur back to nil returns to Inherit.
    frame.set_neomacs_parameter(NeomacsFrameParam::BackdropBlur, Value::NIL);
    assert_eq!(frame.backdrop_blur, FrameBackdropBlurOverride::Inherit);
}

#[test]
fn modify_frame_parameters_validates_backdrop_blur_and_marks_frame_garbaged() {
    crate::test_utils::init_test_tracing();
    use crate::window::DisplayFrameManagerExt;
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let buf = eval.buffer_manager().current_buffer().unwrap().id();
    let fid = eval.frame_manager_mut().create_frame("gui", 800, 600, buf);
    eval.frame_manager_mut().get_mut(fid).unwrap().garbaged = false;

    let frame_val = Value::make_frame(fid.0);
    let ok_alist = Value::list(vec![
        Value::cons(Value::symbol("backdrop-blur"), Value::T),
        Value::cons(Value::symbol("backdrop-blur-radius"), Value::fixnum(12)),
    ]);
    crate::emacs_core::frame::builtin_modify_frame_parameters(&mut eval, &[frame_val, ok_alist])
        .expect("valid backdrop-blur parameters succeed");

    let frame = eval.frame_manager().get(fid).unwrap();
    assert!(
        frame.garbaged,
        "modifying backdrop-blur must mark frame garbaged for immediate repaint"
    );
    assert_eq!(
        frame.backdrop_blur,
        FrameBackdropBlurOverride::Enabled {
            radius: Some(NonZeroBlurRadius::try_new(12.0).unwrap()),
            os_material: None,
        }
    );

    // Invalid parameter signals an error and leaves the previous accepted override intact.
    let bad_alist = Value::list(vec![Value::cons(
        Value::symbol("backdrop-blur"),
        Value::symbol("not-a-material"),
    )]);
    assert!(
        crate::emacs_core::frame::builtin_modify_frame_parameters(
            &mut eval,
            &[frame_val, bad_alist],
        )
        .is_err()
    );
    let frame = eval.frame_manager().get(fid).unwrap();
    assert_eq!(
        frame.backdrop_blur,
        FrameBackdropBlurOverride::Enabled {
            radius: Some(NonZeroBlurRadius::try_new(12.0).unwrap()),
            os_material: None,
        }
    );

    // Repeating the same value is a no-op and must not mark the frame garbaged.
    eval.frame_manager_mut().get_mut(fid).unwrap().garbaged = false;
    crate::emacs_core::frame::builtin_modify_frame_parameters(&mut eval, &[frame_val, ok_alist])
        .expect("idempotent backdrop-blur modify succeeds");
    assert!(
        !eval.frame_manager().get(fid).unwrap().garbaged,
        "idempotent backdrop-blur update must not mark frame garbaged"
    );
}

#[test]
fn invalid_raw_blur_param_does_not_cross_poison_subsequent_radius_updates() {
    crate::test_utils::init_test_tracing();
    use crate::window::{Frame, FrameId, Rect, Window, WindowId};
    use neovm_edit::buffer::BufferId;

    let root = Window::new_leaf(WindowId(1), BufferId(0), Rect::new(0.0, 0.0, 80.0, 60.0));
    let mut frame = Frame::new(
        FrameId(1),
        Value::string("blur"),
        1,
        80,
        60,
        root,
        WindowId(2),
    );

    frame.set_neomacs_parameter(NeomacsFrameParam::BackdropBlur, Value::T);
    // Simulate an invalid raw value landing directly in the alist.
    frame.set_neomacs_parameter(NeomacsFrameParam::BackdropBlur, Value::symbol("bogus"));
    // Subsequent valid radius update must still take effect against the last accepted blur mode.
    frame.set_neomacs_parameter(NeomacsFrameParam::BackdropBlurRadius, Value::fixnum(20));
    assert_eq!(
        frame.backdrop_blur,
        FrameBackdropBlurOverride::Enabled {
            radius: Some(NonZeroBlurRadius::try_new(20.0).unwrap()),
            os_material: None,
        }
    );
}

#[test]
fn make_frame_plain_rejects_invalid_backdrop_blur_parameter() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let bad_alist = Value::list(vec![Value::cons(
        Value::symbol("backdrop-blur"),
        Value::symbol("invalid-mode"),
    )]);
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    assert!(
        crate::emacs_core::window_cmds::make_frame_plain(frames, &mut buffers, &[bad_alist])
            .is_err(),
        "TTY make-frame must validate Neomacs backdrop-blur parameters before creating a frame"
    );
}
