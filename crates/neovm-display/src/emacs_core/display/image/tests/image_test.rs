use super::*;
use crate::emacs_core::image_catalog::{
    AxisSize, ImageAnimationInvalidation, ImageCatalog, ImageEmbeddedMetadata, ImageFrameDelay,
    ImageFrameIndex, ImageHeuristicMask, ImageId, ImageInvalidation, ImageInvalidationResult,
    ImageLayoutExtent, ImageLoadAttempt, ImageLoadToken, ImageLookup, ImageMaskKind,
    ImageMaskPolicy, ImageResolveRequest, ImageResolveSource, ImageSizeLimit, ImageSizeSpec,
    ImageSyncResolution, PendingImage, ReadyImage, ResolvedImageMetadata,
};
use crate::face::{Color, FaceTable};
use neomacs_display_protocol::image_diagnostic::{
    ImageDiagnostic, ImageDiagnosticSubject, ImageFormatName,
};
use neovm_eval::emacs_core::eval::{DisplayHost, GuiFrameHostRequest};
use neovm_value::error::{FlowRef, FlowResultExt as _};
use neovm_value::value::list_to_vec;
use std::sync::{Arc, Mutex};

fn test_image_load(id: u32) -> ImageLoadToken {
    ImageLoadToken::new(
        ImageId::new(id),
        ImageLoadAttempt::new(1).expect("nonzero test attempt"),
    )
}

#[test]
fn image_source_spellings_preserve_bytes_mode_and_decoder_input() {
    use neovm_value::heap_types::LispString;
    use std::hash::{DefaultHasher, Hash, Hasher};

    fn hash(value: &impl Hash) -> u64 {
        let mut state = DefaultHasher::new();
        value.hash(&mut state);
        state.finish()
    }

    for mut uri in [
        LispString::from_utf8("/images/字-é/"),
        LispString::from_unibyte(vec![0xff, b'/']),
        LispString::from_emacs_bytes(vec![0xc0, 0xbf, b'/']),
        LispString::from_utf8("/images/"),
        LispString::from_unibyte(b"/images/".to_vec()),
    ] {
        let _ = uri.intervals_mut();
        assert!(uri.has_intervals());
        let snapshot = ImageBaseUri::from(&uri);
        assert_eq!(snapshot.as_bytes(), uri.as_bytes());
        assert_eq!(snapshot.as_utf8_str(), uri.as_utf8_str());
        assert_eq!(hash(&snapshot), hash(&uri));
        let filename = ImageFileName::from(&uri);
        assert_eq!(filename.as_bytes(), uri.as_bytes());
        assert_eq!(filename.as_utf8_str(), uri.as_utf8_str());
        assert_eq!(hash(&filename), hash(&uri));
    }

    assert_ne!(
        ImageBaseUri::from(&LispString::from_utf8("/images/")),
        ImageBaseUri::from(&LispString::from_unibyte(b"/images/".to_vec())),
    );
    assert_ne!(
        ImageFileName::from(&LispString::from_utf8("/images/")),
        ImageFileName::from(&LispString::from_unibyte(b"/images/".to_vec())),
    );
    assert_eq!(
        ImageFileName::from_utf8("/images/字-é/"),
        ImageFileName::from(&LispString::from_utf8("/images/字-é/")),
    );
}

#[test]
fn image_source_materializes_base_uri_without_lisp_properties() {
    use neovm_value::heap_types::LispString;

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.setup_thread_locals();
    let mut uri = LispString::from_utf8("/images/字/");
    let _ = uri.intervals_mut();
    let items = [
        Value::symbol("image"),
        Value::keyword("data"),
        Value::heap_string(LispString::from_unibyte(vec![0xff, 0x00, 0x80])),
        Value::keyword("base-uri"),
        Value::heap_string(uri),
    ];
    let Some(ImageResolveSource::Data(ImageDataSource::WithBaseUri { data, base_uri })) =
        image_resolve_source_from_items(&items)
    else {
        panic!("data and base URI must retain resource-resolution authority");
    };
    assert_eq!(&*data, &[0xff, 0x00, 0x80]);
    assert_eq!(base_uri.as_utf8_str(), Some("/images/字/"));
    assert!(items[4].as_lisp_string().unwrap().has_intervals());

    let mut filename = LispString::from_unibyte(vec![0xff, b'.', b'p', b'n', b'g']);
    let _ = filename.intervals_mut();
    let mut file_items = items.to_vec();
    file_items.extend([Value::keyword("file"), Value::heap_string(filename)]);
    let Some(ImageResolveSource::File(filename)) = image_resolve_source_from_items(&file_items)
    else {
        panic!("an explicit file must retain precedence over data and base URI");
    };
    assert_eq!(filename.as_bytes(), &[0xff, b'.', b'p', b'n', b'g']);
    assert_eq!(filename.as_utf8_str(), None);
    assert!(file_items[6].as_lisp_string().unwrap().has_intervals());
}

#[derive(Default)]
struct RecordingImageDisplayHost {
    requests: Arc<Mutex<Vec<ImageResolveRequest>>>,
    invalidations: Arc<Mutex<Vec<ImageInvalidation>>>,
    animation_invalidations: Arc<Mutex<Vec<ImageAnimationInvalidation>>>,
    clear_all_calls: Arc<Mutex<usize>>,
    /// Override resolved layout size (default 40×30).
    fixed_size: Option<(u32, u32)>,
    /// Override decoded alpha semantics (default clipping mask).
    fixed_mask: Option<ImageMaskKind>,
    /// Override decoder-owned metadata (default empty, like a plain PNG).
    fixed_embedded: ImageEmbeddedMetadata,
}

impl DisplayHost for RecordingImageDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_image_sync(
        &self,
        request: &ImageResolveRequest,
        _limit: ImageSizeLimit,
        _timeout: std::time::Duration,
    ) -> ImageSyncResolution {
        let (width, height) = self.fixed_size.unwrap_or((40, 30));
        let metadata = ResolvedImageMetadata::from_layout(
            ImageLayoutExtent::new(width, height),
            0,
            true,
            self.fixed_mask.unwrap_or(ImageMaskKind::Clipping),
        )
        .with_embedded(self.fixed_embedded.clone());
        self.requests
            .lock()
            .expect("image requests lock")
            .push(request.clone());
        ImageSyncResolution::Ready(ReadyImage {
            load: test_image_load(9),
            metadata,
        })
    }

    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        Some(self)
    }
}

impl ImageCatalog for RecordingImageDisplayHost {
    fn lookup(&self, request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        self.requests
            .lock()
            .expect("image requests lock")
            .push(request.clone());
        ImageLookup::Pending(PendingImage::new(
            test_image_load(9),
            ImageLayoutExtent::new(0, 0),
        ))
    }

    fn invalidate(&self, invalidation: ImageInvalidation) -> ImageInvalidationResult {
        if matches!(invalidation, ImageInvalidation::All { .. }) {
            *self.clear_all_calls.lock().expect("image clear_all lock") += 1;
        }
        self.invalidations
            .lock()
            .expect("image invalidations lock")
            .push(invalidation);
        ImageInvalidationResult::Changed
    }

    fn invalidate_animation(
        &self,
        invalidation: ImageAnimationInvalidation,
    ) -> ImageInvalidationResult {
        self.animation_invalidations
            .lock()
            .expect("animation invalidations lock")
            .push(invalidation);
        ImageInvalidationResult::Changed
    }
}

// -----------------------------------------------------------------------
// image-type-available-p
// -----------------------------------------------------------------------

#[test]
fn image_type_domain_matches_gnu_available_symbols() {
    crate::test_utils::init_test_tracing();
    assert_eq!(ImageType::from_symbol_name("svg"), Some(ImageType::Svg));
    assert_eq!(ImageType::from_symbol_name("webp"), Some(ImageType::Webp));
    assert_eq!(ImageType::from_symbol_name("png"), Some(ImageType::Png));
    assert_eq!(ImageType::from_symbol_name("gif"), Some(ImageType::Gif));
    assert_eq!(ImageType::from_symbol_name("tiff"), Some(ImageType::Tiff));
    assert_eq!(ImageType::from_symbol_name("jpeg"), Some(ImageType::Jpeg));
    assert_eq!(ImageType::from_symbol_name("xpm"), Some(ImageType::Xpm));
    assert_eq!(ImageType::from_symbol_name("xbm"), Some(ImageType::Xbm));
    assert_eq!(ImageType::from_symbol_name("pbm"), Some(ImageType::Pbm));
    assert_eq!(ImageType::from_symbol_name("jpg"), None);
    assert_eq!(ImageType::from_symbol_name("bmp"), None);
    assert_eq!(ImageType::from_file_extension("bmp"), None);
    assert_eq!(ImageType::from_file_extension("ps"), None);
    assert_eq!(ImageType::from_file_extension("heic"), None);

    assert_eq!(normalize_image_type_name("JPG"), Some("jpeg"));
    assert_eq!(normalize_image_type_name("TIF"), Some("tiff"));
    assert_eq!(normalize_image_type_name("PNG"), Some("png"));
    assert_eq!(normalize_image_type_name("PS"), Some("postscript"));
    assert_eq!(normalize_image_type_name("HEIC"), Some("heic"));
    assert_eq!(normalize_image_type_name("HEIFS"), Some("heic"));
    assert_eq!(normalize_image_type_name("NEOMACS"), None);
    assert_eq!(ImageType::from_file_extension("jpg"), Some(ImageType::Jpeg));
    assert_eq!(
        ImageType::from_file_extension(".tif"),
        Some(ImageType::Tiff)
    );
    assert_eq!(ImageType::from_file_extension("SVGZ"), Some(ImageType::Svg));
    assert_eq!(
        ImageType::from_file_name("toolbar.SEARCH.PNG"),
        Some(ImageType::Png)
    );
    assert_eq!(
        ImageFilenameType::from_file_extension("bmp"),
        Some(ImageFilenameType::Bmp)
    );
    assert_eq!(
        ImageFilenameType::from_file_extension(".ps"),
        Some(ImageFilenameType::Postscript)
    );
    assert_eq!(
        ImageFilenameType::from_file_extension("heifs"),
        Some(ImageFilenameType::Heic)
    );
}

#[test]
fn image_spec_key_domain_matches_gnu_image_keywords() {
    for (keyword, parsed) in [
        (":type", ImageSpecKey::Type),
        (":file", ImageSpecKey::File),
        (":data", ImageSpecKey::Data),
        (":width", ImageSpecKey::Width),
        (":height", ImageSpecKey::Height),
        (":foreground", ImageSpecKey::Foreground),
        (":background", ImageSpecKey::Background),
        (":ascent", ImageSpecKey::Ascent),
        (":margin", ImageSpecKey::Margin),
        (":relief", ImageSpecKey::Relief),
        (":conversion", ImageSpecKey::Conversion),
        (":color-symbols", ImageSpecKey::ColorSymbols),
        (":heuristic-mask", ImageSpecKey::HeuristicMask),
        (":index", ImageSpecKey::Index),
        (":crop", ImageSpecKey::Crop),
        (":rotation", ImageSpecKey::Rotation),
        (":matrix", ImageSpecKey::Matrix),
        (":scale", ImageSpecKey::Scale),
        (":transform-smoothing", ImageSpecKey::TransformSmoothing),
        (":color-adjustment", ImageSpecKey::ColorAdjustment),
        (":mask", ImageSpecKey::Mask),
        (":flip", ImageSpecKey::Flip),
        (":max-width", ImageSpecKey::MaxWidth),
        (":max-height", ImageSpecKey::MaxHeight),
        (":loader", ImageSpecKey::Loader),
        (":pt-width", ImageSpecKey::PtWidth),
        (":pt-height", ImageSpecKey::PtHeight),
        (":base-uri", ImageSpecKey::BaseUri),
        (":css", ImageSpecKey::Css),
        (":animate-buffer", ImageSpecKey::AnimateBuffer),
        (":animate-tardiness", ImageSpecKey::AnimateTardiness),
        (":animate-position", ImageSpecKey::AnimatePosition),
        (":animation", ImageSpecKey::Animation),
        (":format", ImageSpecKey::Format),
    ] {
        assert_eq!(
            ImageSpecKey::from_lisp_value(Value::keyword(keyword)),
            Some(parsed)
        );
        assert_eq!(parsed.keyword(), keyword);
        assert_eq!(parsed.value(), Value::keyword(keyword));
        assert!(parsed.is_value(Value::keyword(keyword)));
    }
    assert_eq!(ImageSpecKey::from_lisp_value(Value::symbol("type")), None);
}

#[test]
fn type_available_png() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![Value::symbol("png")]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_truthy());
}

#[test]
fn type_available_jpeg() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![Value::symbol("jpeg")]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_truthy());
}

#[test]
fn type_available_gif() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![Value::symbol("gif")]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_truthy());
}

#[test]
fn type_available_svg() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![Value::symbol("svg")]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_truthy());
}

#[test]
fn type_available_webp() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![Value::symbol("webp")]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_truthy());
}

#[test]
fn type_available_neomacs() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![Value::symbol("neomacs")]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn type_available_jpg_alias_is_nil() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![Value::symbol("jpg")]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn type_available_bmp_matches_gnu_linux_nil() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![Value::symbol("bmp")]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn type_available_unknown() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![Value::symbol("heic")]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn type_available_wrong_type() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![Value::fixnum(42)]);
    assert!(result.is_err());
}

#[test]
fn type_available_wrong_arity() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type_available_p(vec![]);
    assert!(result.is_err());
}

// -----------------------------------------------------------------------
// image-size
// -----------------------------------------------------------------------

#[test]
fn image_size_pixels() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    let result = builtin_image_size(vec![spec, Value::T]);
    assert!(result.is_err());
}

#[test]
fn image_size_chars() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    let result = builtin_image_size(vec![spec]);
    assert!(result.is_err());
}

#[test]
fn image_size_not_image_spec() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_size(vec![Value::fixnum(42)]);
    assert!(result.is_err());
}

#[test]
fn image_size_wrong_arity() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_size(vec![]);
    assert!(result.is_err());
}

// -----------------------------------------------------------------------
// image-mask-p
// -----------------------------------------------------------------------

#[test]
fn image_mask_p_batch_errors_without_window_system() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    let result = builtin_image_mask_p(vec![spec]);
    assert!(result.is_err());
}

#[test]
fn image_mask_p_not_image() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_mask_p(vec![Value::string("not an image")]);
    assert!(result.is_err());
}

#[test]
fn image_mask_p_resolves_image_and_reports_a_clipping_mask_on_gui_frame() {
    crate::test_utils::init_test_tracing();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        requests: Arc::clone(&requests),
        ..Default::default()
    }));
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    // Recording host publishes an actual clipping-mask kind.
    let result = builtin_image_mask_p_in_context(&mut eval, vec![spec]).unwrap();

    assert_eq!(result, Value::T);
    assert_eq!(requests.lock().expect("image requests lock").len(), 1);
}

#[test]
fn image_mask_p_does_not_confuse_continuous_alpha_with_a_clipping_mask() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        fixed_mask: Some(ImageMaskKind::AlphaChannel),
        ..Default::default()
    }));
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("png"),
        Value::keyword(":file"),
        Value::string("alpha.png"),
    ]);

    let result = builtin_image_mask_p_in_context(&mut eval, vec![spec]).unwrap();

    assert!(result.is_nil());
}

// -----------------------------------------------------------------------
// put-image
// -----------------------------------------------------------------------

#[test]
fn image_area_domain_matches_gnu_margin_symbols() {
    assert_eq!(
        ImageArea::from_symbol_value(Value::symbol("left-margin")),
        Some(ImageArea::LeftMargin)
    );
    assert_eq!(
        ImageArea::from_symbol_value(Value::symbol("right-margin")),
        Some(ImageArea::RightMargin)
    );
    assert_eq!(ImageArea::from_symbol_value(Value::NIL), None);
    assert_eq!(
        ImageArea::from_symbol_value(Value::symbol("Left-Margin")),
        None
    );
    assert_eq!(ImageArea::from_symbol_value(Value::symbol("center")), None);
}

#[test]
fn put_image_requires_image_and_point() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    let result = builtin_put_image(vec![spec, Value::fixnum(1)]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_truthy());
}

#[test]
fn put_image_accepts_char_point() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    let result = builtin_put_image(vec![spec, Value::char('a')]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_truthy());
}

#[test]
fn put_image_bad_point() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    let result = builtin_put_image(vec![spec, Value::string("not a point")]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
            && sig.data.first() == Some(&Value::symbol("integer-or-marker-p"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn put_image_invalid_area() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let result = builtin_put_image(vec![
        spec,
        Value::fixnum(1),
        Value::NIL,
        Value::symbol("center"),
    ]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "error"
            && sig.data.first() == Some(&Value::string("Invalid area center"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn put_image_not_image() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    let result = builtin_put_image(vec![Value::fixnum(1), Value::fixnum(1)]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "error"
            && sig.data.first() == Some(&Value::string("Not an image: 1"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

// -----------------------------------------------------------------------
// insert-image
// -----------------------------------------------------------------------

#[test]
fn insert_image_without_position_returns_true() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    let result = builtin_insert_image(vec![spec]);
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), Value::T);
}

#[test]
fn insert_image_not_image() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    let result = builtin_insert_image(vec![Value::fixnum(42)]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "error"
            && sig.data.first() == Some(&Value::string("Not an image: 42"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn insert_image_invalid_area() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let result = builtin_insert_image(vec![spec, Value::NIL, Value::symbol("center")]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "error"
            && sig.data.first() == Some(&Value::string("Invalid area center"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn insert_image_too_many_args() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let result = builtin_insert_image(vec![
        spec,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]);
    assert!(result.is_err());
}

// -----------------------------------------------------------------------
// remove-images
// -----------------------------------------------------------------------

#[test]
fn remove_images_no_error_for_default_args() {
    crate::test_utils::init_test_tracing();
    let result = builtin_remove_images(vec![Value::fixnum(1), Value::fixnum(100)]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn remove_images_accepts_char_positions() {
    crate::test_utils::init_test_tracing();
    let result = builtin_remove_images(vec![Value::char('a'), Value::char('z')]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn remove_images_bad_start() {
    crate::test_utils::init_test_tracing();
    let result = builtin_remove_images(vec![Value::string("x"), Value::fixnum(100)]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
            && sig.data.first() == Some(&Value::symbol("integer-or-marker-p"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn remove_images_bad_end() {
    crate::test_utils::init_test_tracing();
    let result = builtin_remove_images(vec![Value::fixnum(1), Value::string("x")]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
            && sig.data.first() == Some(&Value::symbol("integer-or-marker-p"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn remove_images_bad_buffer() {
    crate::test_utils::init_test_tracing();
    let result = builtin_remove_images(vec![Value::fixnum(1), Value::fixnum(10), Value::fixnum(1)]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn remove_images_wrong_arity() {
    crate::test_utils::init_test_tracing();
    let result = builtin_remove_images(vec![Value::fixnum(1)]);
    assert!(result.is_err());
}

// -----------------------------------------------------------------------
// image-flush
// -----------------------------------------------------------------------

#[test]
fn image_flush_rejects_non_window_frame() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    let result = builtin_image_flush(vec![spec]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "error"
            && sig.data.first() == Some(&Value::string("Window system frame should be used"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn image_flush_accepts_selected_neo_window_system_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval.edit.buffers.create_buffer("*scratch*");
    let frame = eval
        .frame_manager_mut()
        .create_frame("F1", 960, 640, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("test frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost::default()));

    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let result = builtin_image_flush_in_context(&mut eval, vec![spec]);

    assert!(
        result
            .expect("image-flush should accept GUI frame")
            .is_nil()
    );
}

#[test]
fn image_flush_lisp_call_accepts_selected_neo_window_system_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval.edit.buffers.create_buffer("*scratch*");
    let frame = eval
        .frame_manager_mut()
        .create_frame("F1", 960, 640, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("test frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost::default()));

    let result = eval
        .eval_str(r#"(image-flush '(image :type png :file "test.png"))"#)
        .expect("Lisp image-flush should accept GUI frame");

    assert!(result.is_nil());
}

#[test]
fn image_flush_invalidates_exact_spec_across_its_face_variants() {
    crate::test_utils::init_test_tracing();
    let invalidations = Arc::new(Mutex::new(Vec::new()));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval.edit.buffers.create_buffer("*scratch*");
    let frame = eval
        .frame_manager_mut()
        .create_frame("F1", 960, 640, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("test frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        invalidations: Arc::clone(&invalidations),
        ..Default::default()
    }));

    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("svg"),
        ImageSpecKey::File.value(),
        Value::string("/tmp/watched.svg"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let media_generation = eval.media_generation();
    builtin_image_flush_in_context(&mut eval, vec![spec]).unwrap();

    assert!(matches!(
        invalidations
            .lock()
            .expect("image invalidations lock")
            .as_slice(),
        [ImageInvalidation::Spec { .. }]
    ));
    assert_ne!(
        eval.media_generation(),
        media_generation,
        "logical invalidation must dirty redisplay before renderer retirement"
    );
}

#[test]
fn image_flush_all_frames() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let result = builtin_image_flush(vec![spec, Value::T]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn image_flush_all_frames_invalidates_spec_with_display_host() {
    crate::test_utils::init_test_tracing();
    let invalidations = Arc::new(Mutex::new(Vec::new()));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval.edit.buffers.create_buffer("*scratch*");
    let frame = eval
        .frame_manager_mut()
        .create_frame("F1", 960, 640, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("test frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        invalidations: Arc::clone(&invalidations),
        ..Default::default()
    }));

    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("/tmp/watched-all-frames.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    builtin_image_flush_in_context(&mut eval, vec![spec, Value::T]).unwrap();

    assert!(matches!(
        invalidations
            .lock()
            .expect("image invalidations lock")
            .as_slice(),
        [ImageInvalidation::Spec { .. }]
    ));
}

#[test]
fn image_flush_non_t_frame_errors() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let result = builtin_image_flush(vec![spec, Value::fixnum(1)]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
                && sig.data.first() == Some(&Value::symbol("frame-live-p"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn image_flush_not_image() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_flush(vec![Value::fixnum(42)]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "error"
            && sig.data.first() == Some(&Value::string("Invalid image specification"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

// -----------------------------------------------------------------------
// clear-image-cache
// -----------------------------------------------------------------------

#[test]
fn clear_image_cache_no_args() {
    crate::test_utils::init_test_tracing();
    let result = builtin_clear_image_cache(vec![]);
    assert!(result.is_err());
}

#[test]
fn clear_image_cache_nil_filter_errors() {
    crate::test_utils::init_test_tracing();
    let result = builtin_clear_image_cache(vec![Value::NIL]);
    assert!(result.is_err());
}

#[test]
fn clear_image_cache_with_filter() {
    crate::test_utils::init_test_tracing();
    let result = builtin_clear_image_cache(vec![Value::T]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn clear_image_cache_animation_cache_non_list() {
    crate::test_utils::init_test_tracing();
    let result = builtin_clear_image_cache(vec![Value::T, Value::T]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
            && sig.data.first() == Some(&Value::symbol("listp"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn clear_image_cache_nil_second_arg_but_valid_filter() {
    crate::test_utils::init_test_tracing();
    let result = builtin_clear_image_cache(vec![Value::T, Value::NIL]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn clear_image_cache_with_animation_cache_list() {
    crate::test_utils::init_test_tracing();
    let cache_arg = Value::list(vec![Value::symbol("foo"), Value::symbol("bar")]);
    let result = builtin_clear_image_cache(vec![Value::T, cache_arg]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn clear_image_cache_nil_filter_clears_catalog_with_gui_host() {
    crate::test_utils::init_test_tracing();
    let clear_all_calls = Arc::new(Mutex::new(0usize));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        clear_all_calls: Arc::clone(&clear_all_calls),
        ..Default::default()
    }));

    builtin_clear_image_cache_in_context(&mut eval, vec![]).unwrap();
    builtin_clear_image_cache_in_context(&mut eval, vec![Value::NIL]).unwrap();
    builtin_clear_image_cache_in_context(&mut eval, vec![Value::T]).unwrap();

    assert_eq!(*clear_all_calls.lock().unwrap(), 3);
}

#[test]
fn clear_image_cache_all_invalidates_media_even_when_catalog_reports_unchanged() {
    #[derive(Default)]
    struct ToolbarOnlyClearHost {
        clear_all_presentations: Arc<Mutex<Vec<u64>>>,
    }

    impl DisplayHost for ToolbarOnlyClearHost {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self)
        }
    }

    impl ImageCatalog for ToolbarOnlyClearHost {
        fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            ImageLookup::Pending(PendingImage::new(
                test_image_load(1),
                ImageLayoutExtent::new(0, 0),
            ))
        }

        fn invalidate(&self, invalidation: ImageInvalidation) -> ImageInvalidationResult {
            if let ImageInvalidation::All {
                cleared_after_presentation,
            } = invalidation
            {
                self.clear_all_presentations
                    .lock()
                    .unwrap()
                    .push(cleared_after_presentation);
            }
            // No editor images were in the catalog — only chrome/toolbar textures
            // existed on the renderer.
            ImageInvalidationResult::Unchanged
        }

        fn invalidate_animation(
            &self,
            _invalidation: ImageAnimationInvalidation,
        ) -> ImageInvalidationResult {
            ImageInvalidationResult::Unchanged
        }
    }

    crate::test_utils::init_test_tracing();
    let clear_all_presentations = Arc::new(Mutex::new(Vec::new()));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_display_host(Box::new(ToolbarOnlyClearHost {
        clear_all_presentations: Arc::clone(&clear_all_presentations),
    }));

    let issued_presentation = eval.begin_interaction_presentation();
    let media_before = eval.media_generation();
    let redisplay_before = eval.redisplay_generation();
    builtin_clear_image_cache_in_context(&mut eval, vec![Value::T]).unwrap();

    assert_eq!(
        *clear_all_presentations.lock().unwrap(),
        vec![issued_presentation],
        "wholesale clear-image-cache must forward the evaluator's latest presentation fence"
    );
    assert!(
        eval.media_generation() > media_before,
        "wholesale clear-image-cache must invalidate media even when only toolbar icons were cached"
    );
    assert!(
        eval.redisplay_generation() > redisplay_before,
        "wholesale clear-image-cache must trigger the next redisplay so toolbar icons re-realize"
    );
}

#[test]
fn clear_image_cache_filename_filter_invalidates_source() {
    crate::test_utils::init_test_tracing();
    let invalidations = Arc::new(Mutex::new(Vec::new()));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        invalidations: Arc::clone(&invalidations),
        ..Default::default()
    }));

    builtin_clear_image_cache_in_context(&mut eval, vec![Value::string("/tmp/only-this.png")])
        .unwrap();

    assert!(matches!(
        invalidations.lock().unwrap().as_slice(),
        [ImageInvalidation::Dependency(ImageResolveSource::File(path))]
            if path.as_utf8_str() == Some("/tmp/only-this.png")
    ));
}

#[test]
fn clear_image_cache_animation_filter_skips_image_clear() {
    crate::test_utils::init_test_tracing();
    let clear_all_calls = Arc::new(Mutex::new(0usize));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        clear_all_calls: Arc::clone(&clear_all_calls),
        ..Default::default()
    }));
    let anim = Value::list(vec![Value::symbol("anim"), Value::symbol("entry")]);
    builtin_clear_image_cache_in_context(&mut eval, vec![Value::T, anim]).unwrap();
    assert_eq!(*clear_all_calls.lock().unwrap(), 0);
}

#[test]
fn clear_image_cache_animation_filter_retires_only_its_sequence_source() {
    crate::test_utils::init_test_tracing();
    let image_invalidations = Arc::new(Mutex::new(Vec::new()));
    let animation_invalidations = Arc::new(Mutex::new(Vec::new()));
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        invalidations: Arc::clone(&image_invalidations),
        animation_invalidations: Arc::clone(&animation_invalidations),
        ..Default::default()
    }));
    let image = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("gif"),
        Value::keyword("file"),
        Value::string("/tmp/animated.gif"),
        Value::keyword("index"),
        Value::fixnum(3),
    ]);

    builtin_clear_image_cache_in_context(&mut eval, vec![Value::NIL, image]).unwrap();

    assert!(image_invalidations.lock().unwrap().is_empty());
    assert!(matches!(
        animation_invalidations.lock().unwrap().as_slice(),
        [ImageAnimationInvalidation::Source(ImageResolveSource::File(path))]
            if path.as_utf8_str() == Some("/tmp/animated.gif")
    ));
}

#[test]
fn image_cache_size_is_zero() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_cache_size(vec![]);
    assert_eq!(result.unwrap(), Value::fixnum(0));
}

#[test]
fn image_c_variables_match_gnu_defaults() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval.eval_str(
            "(list (boundp 'image-cache-eviction-delay)
                   image-cache-eviction-delay
                   (boundp 'max-image-size)
                   max-image-size
                   (fboundp 'image-cache-size)
                   (boundp 'image-cache-size))"
        )
        .expect("image variables should be readable"),
        Value::list(vec![
            Value::T,
            Value::fixnum(300),
            Value::T,
            Value::make_float(10.0),
            Value::T,
            Value::NIL,
        ])
    );
}

#[test]
fn imagep_matches_image_spec_shape() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    assert!(builtin_imagep(vec![spec]).unwrap().is_truthy());
    assert!(builtin_imagep(vec![Value::fixnum(1)]).unwrap().is_nil());
    assert!(
        builtin_imagep(vec![Value::list(vec![
            Value::symbol("image"),
            Value::keyword("type"),
            Value::symbol("png"),
        ])])
        .unwrap()
        .is_nil()
    );
    assert!(
        builtin_imagep(vec![Value::list(vec![
            Value::symbol("image"),
            Value::keyword("file"),
            Value::string("x.png"),
        ])])
        .unwrap()
        .is_nil()
    );
    assert!(
        builtin_imagep(vec![Value::list(vec![
            Value::symbol("image"),
            Value::symbol("type"),
            Value::symbol("png"),
            Value::symbol("file"),
            Value::string("x.png"),
        ])])
        .unwrap()
        .is_nil(),
        "GNU valid_image_p requires exact keyword symbols such as :type and :file"
    );
}

#[test]
fn xpm_duplicate_validation_guard_rejects_uninterned_color_symbols() {
    crate::test_utils::init_test_tracing();
    let lookalike = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol(
        ":color-symbols",
    ));
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("xpm"),
        Value::keyword("data"),
        Value::string(
            "/* XPM */\nstatic char *image[] = {\n\"2 1 1 1\",\n\"a c #ff0000\",\n\"aa\"};\n",
        ),
        Value::keyword("color-symbols"),
        Value::NIL,
        lookalike,
        Value::NIL,
    ]);

    // Guard for existing GNU validation, not the Row F first-selection RED.
    // GNU parse_image_spec recognizes validation keys by symbol name,
    // independently of image_spec_value's EQ-based property lookup.
    assert!(!is_image_spec(&spec));
}

#[test]
fn xpm_imagep_validates_color_symbols_alist() {
    crate::test_utils::init_test_tracing();
    let spec_with = |kind: &'static str, color_symbols: Value| {
        Value::list(vec![
            Value::symbol("image"),
            Value::keyword(":type"),
            Value::symbol(kind),
            Value::keyword(":data"),
            Value::string("/* XPM */"),
            Value::keyword(":color-symbols"),
            color_symbols,
        ])
    };
    let xpm_with = |color_symbols: Value| spec_with("xpm", color_symbols);
    let png_with = |color_symbols: Value| spec_with("png", color_symbols);

    let valid = Value::list(vec![Value::cons(
        Value::string("col1"),
        Value::string("#999900"),
    )]);
    assert!(builtin_imagep(vec![xpm_with(valid)]).unwrap().is_truthy());
    assert!(
        builtin_imagep(vec![xpm_with(Value::NIL)])
            .unwrap()
            .is_truthy()
    );
    // Non-list atom, non-string car, non-string cdr, non-cons element, improper list.
    assert!(
        builtin_imagep(vec![xpm_with(Value::string("bad"))])
            .unwrap()
            .is_nil()
    );
    let bad_car = Value::list(vec![Value::cons(
        Value::fixnum(1),
        Value::string("#999900"),
    )]);
    assert!(builtin_imagep(vec![xpm_with(bad_car)]).unwrap().is_nil());
    let bad_cdr = Value::list(vec![Value::cons(Value::string("col1"), Value::fixnum(1))]);
    assert!(builtin_imagep(vec![xpm_with(bad_cdr)]).unwrap().is_nil());
    let non_cons = Value::list(vec![Value::string("col1")]);
    assert!(builtin_imagep(vec![xpm_with(non_cons)]).unwrap().is_nil());
    let improper = Value::cons(
        Value::cons(Value::string("col1"), Value::string("#999900")),
        Value::string("tail"),
    );
    assert!(builtin_imagep(vec![xpm_with(improper)]).unwrap().is_nil());

    // Circular `:color-symbols` on XPM must fail without hanging.
    let circular = Value::cons(
        Value::cons(Value::string("col1"), Value::string("#999900")),
        Value::NIL,
    );
    circular.set_cdr(circular);
    assert!(
        builtin_imagep(vec![xpm_with(circular)]).unwrap().is_nil(),
        "circular :color-symbols on XPM must return nil"
    );

    // Duplicate `:color-symbols` on XPM must fail (GNU `parse_image_spec`).
    let xpm_dup = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("xpm"),
        Value::keyword(":data"),
        Value::string("/* XPM */"),
        Value::keyword(":color-symbols"),
        Value::NIL,
        Value::keyword(":color-symbols"),
        Value::NIL,
    ]);
    assert!(
        builtin_imagep(vec![xpm_dup]).unwrap().is_nil(),
        "duplicate :color-symbols on XPM must return nil"
    );
    let xpm_dup_bad = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("xpm"),
        Value::keyword(":data"),
        Value::string("/* XPM */"),
        Value::keyword(":color-symbols"),
        Value::NIL,
        Value::keyword(":color-symbols"),
        Value::string("bad"),
    ]);
    assert!(
        builtin_imagep(vec![xpm_dup_bad]).unwrap().is_nil(),
        "duplicate :color-symbols on XPM (nil + invalid) must return nil"
    );

    // Non-XPM specs ignore `:color-symbols` (invalid, improper, circular, duplicate all return t).
    assert!(
        builtin_imagep(vec![png_with(Value::string("bad"))])
            .unwrap()
            .is_truthy()
    );
    let png_improper = Value::cons(
        Value::cons(Value::string("col1"), Value::string("#999900")),
        Value::string("tail"),
    );
    assert!(
        builtin_imagep(vec![png_with(png_improper)])
            .unwrap()
            .is_truthy()
    );
    let png_circular_before_type = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":color-symbols"),
        circular,
        Value::keyword(":type"),
        Value::symbol("png"),
        Value::keyword(":data"),
        Value::string("x"),
    ]);
    assert!(
        builtin_imagep(vec![png_with(circular)])
            .unwrap()
            .is_truthy(),
        "circular :color-symbols on PNG must return t without hanging"
    );
    assert!(
        builtin_imagep(vec![png_circular_before_type])
            .unwrap()
            .is_truthy(),
        "circular :color-symbols before :type png must return t without hanging"
    );
    let png_dup = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("png"),
        Value::keyword(":data"),
        Value::string("x"),
        Value::keyword(":color-symbols"),
        Value::NIL,
        Value::keyword(":color-symbols"),
        Value::NIL,
    ]);
    assert!(builtin_imagep(vec![png_dup]).unwrap().is_truthy());

    // Unibyte non-UTF-8 string cdr is still a valid Lisp string for GNU `xpm_valid_color_symbols_p`.
    let unibyte_cdr = Value::list(vec![Value::cons(
        Value::string("col1"),
        Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
            0xff,
        ])),
    )]);
    assert!(
        builtin_imagep(vec![xpm_with(unibyte_cdr)])
            .unwrap()
            .is_truthy()
    );
}

#[test]
fn xpm_color_symbols_extraction_preserves_order_and_distinguishes_requests() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    crate::test_utils::init_test_tracing();
    let _eval = Context::new(crate::test_utils::unit_runtime());
    let hash_of = |req: &ImageResolveRequest| -> u64 {
        let mut h = DefaultHasher::new();
        req.hash(&mut h);
        h.finish()
    };
    let make_spec = |entries: Vec<Value>| {
        Value::list(vec![
            Value::symbol("image"),
            Value::keyword(":type"),
            Value::symbol("xpm"),
            Value::keyword(":data"),
            Value::string("/* XPM */\nstatic char *g[] = {\"1 1 1 1\", \"+ s col1\", \"+\"};"),
            Value::keyword(":color-symbols"),
            Value::list(entries),
        ])
    };

    // 1. Duplicate keys preserve first-wins `Fassoc` order, and reversed order differs.
    let dup_spec = make_spec(vec![
        Value::cons(Value::string("col1"), Value::string("#999900")),
        Value::cons(Value::string("col1"), Value::string("#00ff00")),
        Value::cons(Value::string("col2"), Value::string("#cccc00")),
    ]);
    let dup_syms = image_color_symbols_from_items(&list_to_vec(&dup_spec).unwrap());
    assert_eq!(dup_syms.lookup("col1"), Some("#999900"));
    assert_eq!(dup_syms.lookup("col2"), Some("#cccc00"));

    let rev_spec = make_spec(vec![
        Value::cons(Value::string("col2"), Value::string("#cccc00")),
        Value::cons(Value::string("col1"), Value::string("#999900")),
    ]);
    let fwd_spec = make_spec(vec![
        Value::cons(Value::string("col1"), Value::string("#999900")),
        Value::cons(Value::string("col2"), Value::string("#cccc00")),
    ]);
    assert_ne!(
        image_color_symbols_from_items(&list_to_vec(&fwd_spec).unwrap()),
        image_color_symbols_from_items(&list_to_vec(&rev_spec).unwrap()),
    );

    // 2. Non-UTF-8 unibyte cdr on first entry shadows later entry (GNU `Fassoc`
    //    stops at the first key and fails color resolution instead of hitting #00ff00).
    let shadow_spec = make_spec(vec![
        Value::cons(
            Value::string("col1"),
            Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
                0xff,
            ])),
        ),
        Value::cons(Value::string("col1"), Value::string("#00ff00")),
    ]);
    let shadow_syms = image_color_symbols_from_items(&list_to_vec(&shadow_spec).unwrap());
    assert_eq!(
        shadow_syms.lookup("col1"),
        Some(""),
        "non-UTF-8 first cdr must shadow later entry with empty unresolvable string"
    );

    // 3. Real `ImageResolveRequest`s with identical XPM `:data` and distinct
    //    `:color-symbols` (the `gamegrid-colorize-glyph` per-cell contract)
    //    must compare unequal and hash distinctly.
    let yellow_spec = make_spec(vec![
        Value::cons(Value::string("col1"), Value::string("#999900")),
        Value::cons(Value::string("col2"), Value::string("#cccc00")),
    ]);
    let yellow_spec_copy = make_spec(vec![
        Value::cons(Value::string("col1"), Value::string("#999900")),
        Value::cons(Value::string("col2"), Value::string("#cccc00")),
    ]);
    let blue_spec = make_spec(vec![
        Value::cons(Value::string("col1"), Value::string("#000099")),
        Value::cons(Value::string("col2"), Value::string("#0000cc")),
    ]);
    let req_yellow = standalone_image_resolve_request_from_spec(
        &yellow_spec,
        ImageScaleEnvironment::default(),
        (0, 0),
    )
    .expect("yellow XPM request");
    let req_yellow_copy = standalone_image_resolve_request_from_spec(
        &yellow_spec_copy,
        ImageScaleEnvironment::default(),
        (0, 0),
    )
    .expect("yellow copy XPM request");
    let req_blue = standalone_image_resolve_request_from_spec(
        &blue_spec,
        ImageScaleEnvironment::default(),
        (0, 0),
    )
    .expect("blue XPM request");

    assert_eq!(req_yellow, req_yellow_copy);
    assert_eq!(hash_of(&req_yellow), hash_of(&req_yellow_copy));
    assert_ne!(req_yellow, req_blue);
    assert_ne!(hash_of(&req_yellow), hash_of(&req_blue));
    assert_eq!(req_yellow.color_symbols.lookup("col1"), Some("#999900"));
    assert_eq!(req_blue.color_symbols.lookup("col1"), Some("#000099"));

    // 4. Non-XPM specs ignore `:color-symbols` (even valid or circular) and
    //    circular `:color-symbols` on XPM terminates safely with empty symbols.
    let circular = Value::cons(
        Value::cons(Value::string("col1"), Value::string("#999900")),
        Value::NIL,
    );
    circular.set_cdr(circular);
    let png_valid_syms = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("png"),
        Value::keyword(":data"),
        Value::string("x"),
        Value::keyword(":color-symbols"),
        Value::list(vec![Value::cons(
            Value::string("col1"),
            Value::string("#999900"),
        )]),
    ]);
    assert!(
        image_color_symbols_from_items(&list_to_vec(&png_valid_syms).unwrap()).is_empty(),
        "non-XPM specs must not populate color_symbols"
    );
    let png_circular_syms = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("png"),
        Value::keyword(":data"),
        Value::string("x"),
        Value::keyword(":color-symbols"),
        circular,
    ]);
    assert!(
        image_color_symbols_from_items(&list_to_vec(&png_circular_syms).unwrap()).is_empty(),
        "non-XPM circular :color-symbols must return empty without hanging"
    );
    let xpm_circular_syms = Value::list(vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("xpm"),
        Value::keyword(":data"),
        Value::string("/* XPM */"),
        Value::keyword(":color-symbols"),
        circular,
    ]);
    assert!(
        image_color_symbols_from_items(&list_to_vec(&xpm_circular_syms).unwrap()).is_empty(),
        "XPM circular :color-symbols must return empty without hanging"
    );
}

#[test]
fn image_metadata_non_spec_returns_nil() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_metadata(vec![Value::fixnum(1)]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn image_metadata_window_system_error_shape() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let result = builtin_image_metadata(vec![spec]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "error"
            && sig.data.first() == Some(&Value::string("Window system frame should be used"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn image_metadata_second_arg_validates_frame_designator() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let result = builtin_image_metadata(vec![spec, Value::T]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
            && sig.data.first() == Some(&Value::symbol("frame-live-p"))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn image_metadata_returns_nil_on_gui_frame_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost::default()));
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    // GNU image-metadata returns the decoder's lisp_data, nil for a plain
    // image; Neomacs matches that and surfaces geometry via
    // neomacs-image-extent instead.
    let meta = builtin_image_metadata_in_context(&mut eval, vec![spec]).unwrap();
    assert!(
        meta.is_nil(),
        "image-metadata should be nil like GNU, got {meta:?}"
    );
}

#[test]
fn image_metadata_converts_typed_animation_metadata_at_the_lisp_boundary() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        fixed_embedded: ImageEmbeddedMetadata::animation(
            2,
            ImageFrameDelay::milliseconds(40, 1).unwrap(),
        ),
        ..RecordingImageDisplayHost::default()
    }));
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("gif"),
        ImageSpecKey::File.value(),
        Value::string("animated.gif"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    let metadata = builtin_image_metadata_in_context(&mut eval, vec![spec]).unwrap();
    let items = list_to_vec(&metadata).expect("GNU metadata plist");
    assert_eq!(
        items,
        vec![
            Value::symbol("count"),
            Value::fixnum(2),
            Value::symbol("delay"),
            Value::make_float(0.04),
        ]
    );
}

#[test]
fn image_metadata_preserves_gnu_default_animation_delay_marker() {
    crate::test_utils::init_test_tracing();
    let metadata = image_embedded_metadata_to_lisp(&ImageEmbeddedMetadata::animation(
        2,
        ImageFrameDelay::UseDefault,
    ));

    assert_eq!(
        list_to_vec(&metadata).expect("GNU metadata plist"),
        vec![
            Value::symbol("count"),
            Value::fixnum(2),
            Value::symbol("delay"),
            Value::T,
        ]
    );
}

#[test]
fn neomacs_image_extent_returns_size_plist_on_gui_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost::default()));
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("test.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);

    let meta = builtin_neomacs_image_extent_in_context(&mut eval, vec![spec]).unwrap();
    let items = list_to_vec(&meta).expect("extent plist");
    assert!(
        items
            .windows(2)
            .any(|w| { w[0] == Value::keyword("width") && w[1] == Value::fixnum(40) })
    );
    assert!(
        items
            .windows(2)
            .any(|w| { w[0] == Value::keyword("height") && w[1] == Value::fixnum(30) })
    );
    // Without :scale default, layout equals image-pixel space.
    assert!(
        items
            .windows(2)
            .any(|w| { w[0] == Value::keyword("pixel-width") && w[1] == Value::fixnum(40) })
    );
    assert!(
        items
            .windows(2)
            .any(|w| { w[0] == Value::keyword("pixel-height") && w[1] == Value::fixnum(30) })
    );
    assert!(
        items
            .windows(2)
            .any(|w| { w[0] == Value::keyword("background-transparent") && w[1] == Value::T })
    );
}

// -----------------------------------------------------------------------
// image-type
// -----------------------------------------------------------------------

#[test]
fn image_type_png() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type(vec![Value::string("test.png")]);
    assert!(result.is_ok());
    assert_eq!(result.unwrap().as_bare_symbol_name(), Some("png"));
}

#[test]
fn image_type_svg() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type(vec![Value::string("icon.svg")]);
    assert!(result.is_ok());
    assert_eq!(result.unwrap().as_bare_symbol_name(), Some("svg"));
}

#[test]
fn image_type_not_image() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    let result = builtin_image_type(vec![Value::fixnum(42)]);
    assert!(result.is_err());
}

#[test]
fn image_type_wrong_arity() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type(vec![]);
    assert!(result.is_err());
}

#[test]
fn image_type_from_filename_extension() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type(vec![Value::string("foo.JPG")]);
    assert!(result.is_ok());
    assert_eq!(result.unwrap().as_bare_symbol_name(), Some("jpeg"));
}

#[test]
fn image_type_explicit_type() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    let result = builtin_image_type(vec![
        Value::string("no-extension"),
        Value::symbol("png"),
        Value::NIL,
    ]);
    assert!(result.is_ok());
    assert_eq!(result.unwrap().as_bare_symbol_name(), Some("png"));
}

#[test]
fn image_type_unknown_signals() {
    crate::test_utils::init_test_tracing();
    let result = builtin_image_type(vec![Value::string("unknown.bin")]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "unknown-image-type"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

// -----------------------------------------------------------------------
// image-transforms-p
// -----------------------------------------------------------------------

#[test]
fn image_transforms_p_reports_the_transforms_neomacs_implements() {
    // GNU returns the LIST of capabilities a window-system frame supports, not
    // `t` (src/image.c:12843). Neomacs scales images (`ImageScalePolicy` /
    // `ImageRealization`) but has no rotation in the pipeline, so it reports
    // `(scale)` — the same shape GNU's own scale-only build returns
    // (`HAVE_NTGUI` -> `list1 (Qscale)`, image.c:12867).
    //
    // Reporting this honestly is what lets telega.el past its startup
    // `cl-assert`: it accepts either imagemagick or native transforms, and
    // its own comment says imagemagick is NOT required when transforms exist.
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));

    let result = builtin_image_transforms_p(&mut eval, vec![]).expect("image-transforms-p");

    assert_eq!(
        list_to_vec(&result).expect("capability list"),
        vec![Value::symbol("scale"), Value::symbol("rotate90")],
        "a window-system frame advertises exactly what the pipeline implements"
    );
}

#[test]
fn image_transforms_p_is_nil_without_a_window_system() {
    // GNU gates the whole thing on FRAME_WINDOW_P: a TTY frame has no native
    // transforms. telega.el relies on this — it skips the requirement entirely
    // when there is no graphical frame.
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;

    let result = builtin_image_transforms_p(&mut eval, vec![Value::make_frame(frame_id)])
        .expect("image-transforms-p");

    assert!(
        result.is_nil(),
        "TTY frames report no native transforms, got {result:?}"
    );
}

#[test]
fn image_transforms_p_with_frame() {
    crate::test_utils::init_test_tracing();
    // `nil` means "the selected frame"; a TTY selected frame reports nothing.
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let result = builtin_image_transforms_p(&mut eval, vec![Value::NIL]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn image_transforms_p_with_non_integer_or_small_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_image_transforms_p(&mut eval, vec![Value::fixnum(1)]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
                && sig.data
                    == vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn image_transforms_p_too_many_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_image_transforms_p(&mut eval, vec![Value::NIL, Value::NIL]);
    assert!(result.is_err());
}

// -----------------------------------------------------------------------
// Helpers
// -----------------------------------------------------------------------

#[test]
fn plist_get_basic() {
    crate::test_utils::init_test_tracing();
    let plist = Value::list(vec![
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("file"),
        Value::string("test.png"),
    ]);
    let val = plist_get(&plist, &Value::keyword("type"));
    assert_eq!(val.as_bare_symbol_name(), Some("png"));

    let file = plist_get(&plist, &Value::keyword("file"));
    assert_eq!(file.as_utf8_str(), Some("test.png"));
}

#[test]
fn plist_get_missing() {
    crate::test_utils::init_test_tracing();
    let plist = Value::list(vec![Value::keyword("type"), Value::symbol("png")]);
    let val = plist_get(&plist, &Value::keyword("missing"));
    assert!(val.is_nil());
}

#[test]
fn is_image_spec_valid() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("file"),
        Value::string("test.png"),
    ]);
    assert!(is_image_spec(&spec));
}

#[test]
fn is_image_spec_rejects_bare_property_names_like_gnu() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::symbol("type"),
        Value::symbol("png"),
        Value::symbol("file"),
        Value::string("test.png"),
    ]);
    assert!(!is_image_spec(&spec));
}

#[test]
fn is_image_spec_bare_plist() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![Value::keyword("type"), Value::symbol("png")]);
    assert!(!is_image_spec(&spec));
}

#[test]
fn is_image_spec_not_image() {
    crate::test_utils::init_test_tracing();
    assert!(!is_image_spec(&Value::fixnum(42)));
    assert!(!is_image_spec(&Value::NIL));
    assert!(!is_image_spec(&Value::string("not an image")));
}

#[test]
fn is_image_spec_empty_list() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![]);
    assert!(!is_image_spec(&spec));
}

#[test]
fn is_image_spec_requires_supported_type_and_one_source() {
    crate::test_utils::init_test_tracing();
    let valid_file = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("file"),
        Value::string("x.png"),
    ]);
    assert!(is_image_spec(&valid_file));

    let valid_data = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("data"),
        Value::string("raw"),
    ]);
    assert!(is_image_spec(&valid_data));

    let unsupported_type = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("jpg"),
        Value::keyword("file"),
        Value::string("x.jpg"),
    ]);
    assert!(!is_image_spec(&unsupported_type));

    let both_sources = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("file"),
        Value::string("x.png"),
        Value::keyword("data"),
        Value::string("raw"),
    ]);
    assert!(!is_image_spec(&both_sources));

    let missing_source = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
    ]);
    assert!(!is_image_spec(&missing_source));
}

#[test]
fn image_spec_plist_with_image_prefix() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
    ]);
    let plist = image_spec_plist(&spec);
    let val = plist_get(&plist, &Value::keyword("type"));
    assert_eq!(val.as_bare_symbol_name(), Some("png"));
}

#[test]
fn image_spec_plist_bare() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![Value::keyword("type"), Value::symbol("jpeg")]);
    let plist = image_spec_plist(&spec);
    let val = plist_get(&plist, &Value::keyword("type"));
    assert_eq!(val.as_bare_symbol_name(), Some("jpeg"));
}

#[test]
fn image_types_bootstrap_list_matches_gnu_linux_order() {
    crate::test_utils::init_test_tracing();
    let eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let image_types = eval
        .obarray()
        .symbol_value_copied("image-types")
        .expect("image-types should be bound");
    assert_eq!(
        image_types,
        Value::list(vec![
            Value::symbol("svg"),
            Value::symbol("webp"),
            Value::symbol("png"),
            Value::symbol("gif"),
            Value::symbol("tiff"),
            Value::symbol("jpeg"),
            Value::symbol("xpm"),
            Value::symbol("xbm"),
            Value::symbol("pbm"),
        ])
    );
}

#[test]
fn image_size_uses_display_host_resolution_in_gui_context() {
    crate::test_utils::init_test_tracing();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        requests: Arc::clone(&requests),
        ..Default::default()
    }));
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("file"),
        Value::string("/tmp/neomacs-image-size.png"),
        Value::keyword("max-width"),
        Value::fixnum(40),
        Value::keyword("max-height"),
        Value::fixnum(30),
    ]);

    let result = builtin_image_size_in_context(&mut eval, vec![spec, Value::T]).unwrap();
    assert_eq!(result.cons_car(), Value::fixnum(40));
    assert_eq!(result.cons_cdr(), Value::fixnum(30));

    let requests = requests.lock().expect("image requests lock");
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].size,
        ImageSizeSpec::new(AxisSize::AtMost(40), AxisSize::AtMost(30)),
        ":max-width/:max-height stay CLAMPS; only :width/:height are targets"
    );
}

/// Issue #1084: on HiDPI/Retina, `image-size` (PIXELS=t and PIXELS=nil) and
/// redisplay layout share one logical pixel space; `device_scale` only drives
/// physical GPU rasterization.
#[test]
fn image_size_pixels_and_char_units_agree_with_logical_layout_on_hidpi() {
    struct GeometryResolvingHost {
        native: (u32, u32),
    }

    impl ImageCatalog for GeometryResolvingHost {
        fn lookup(&self, request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            let geometry = request.realization.resolve_geometry(
                request.size,
                neomacs_display_protocol::ImageNativeExtent::new(self.native.0, self.native.1),
                request.rotation,
            );
            ImageLookup::Ready(ReadyImage {
                load: test_image_load(10),
                metadata: ResolvedImageMetadata::from_layout(
                    geometry.layout(),
                    0,
                    false,
                    ImageMaskKind::None,
                ),
            })
        }
    }

    impl DisplayHost for GeometryResolvingHost {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resolve_image_sync(
            &self,
            request: &ImageResolveRequest,
            limit: ImageSizeLimit,
            _timeout: std::time::Duration,
        ) -> ImageSyncResolution {
            match self.lookup(request.clone(), limit) {
                ImageLookup::Ready(ready) => ImageSyncResolution::Ready(ready),
                _ => unreachable!("test host always returns Ready"),
            }
        }

        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self)
        }
    }

    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.device_scale_factor = 2.0;
        frame.char_width = 7.0;
        frame.char_height = 14.0;
    }
    eval.set_display_host(Box::new(GeometryResolvingHost {
        native: (3400, 4400),
    }));

    for scale_val in [Value::symbol("default"), Value::make_float(1.0)] {
        let spec = Value::list(vec![
            Value::symbol("image"),
            Value::keyword("type"),
            Value::symbol("png"),
            Value::keyword("file"),
            Value::string("/nonexistent/docview-page.png"),
            Value::keyword("width"),
            Value::fixnum(400),
            Value::keyword("scale"),
            scale_val,
        ]);
        let in_pixels = builtin_image_size_in_context(&mut eval, vec![spec, Value::T]).unwrap();
        assert_eq!(in_pixels.cons_car(), Value::fixnum(400));
        assert_eq!(in_pixels.cons_cdr(), Value::fixnum(518));

        let in_chars = builtin_image_size_in_context(&mut eval, vec![spec]).unwrap();
        assert_eq!(in_chars.cons_car(), Value::make_float(400.0 / 7.0));
        assert_eq!(in_chars.cons_cdr(), Value::make_float(518.0 / 14.0));
    }
}

/// GNU includes 2×(:margin) and |:relief| in Fimage_size pixel extents.
#[test]
fn image_size_includes_margin_and_relief_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.set_display_host(Box::new(RecordingImageDisplayHost::default()));
    // Host returns 40×30; margin 5 → +10 each axis; relief 2 → +4 each.
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("file"),
        Value::string("/nonexistent/margin-size.png"),
        Value::keyword("margin"),
        Value::fixnum(5),
        Value::keyword("relief"),
        Value::fixnum(2),
    ]);
    let result = builtin_image_size_in_context(&mut eval, vec![spec, Value::T]).unwrap();
    assert_eq!(result.cons_car(), Value::fixnum(40 + 2 * (5 + 2)));
    assert_eq!(result.cons_cdr(), Value::fixnum(30 + 2 * (5 + 2)));
}

/// GNU `Fimage_size`: PIXELS nil → floats in canonical character units
/// (`width / FRAME_COLUMN_WIDTH`, `height / FRAME_LINE_HEIGHT`); non-nil →
/// fixnum pixels. Regression for https://github.com/eval-exec/neomacs/issues/243.
#[test]
fn image_size_pixels_nil_returns_character_units_as_floats() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.char_width = 10.0;
        frame.char_height = 20.0;
    }
    eval.set_display_host(Box::new(RecordingImageDisplayHost::default()));
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("file"),
        Value::string("/tmp/neomacs-image-size-chars.png"),
    ]);

    // Recording host returns 40×30 metadata.
    let in_chars = builtin_image_size_in_context(&mut eval, vec![spec]).unwrap();
    assert_eq!(in_chars.cons_car(), Value::make_float(4.0)); // 40 / 10
    assert_eq!(in_chars.cons_cdr(), Value::make_float(1.5)); // 30 / 20

    let explicit_nil = builtin_image_size_in_context(&mut eval, vec![spec, Value::NIL]).unwrap();
    assert_eq!(explicit_nil.cons_car(), Value::make_float(4.0));
    assert_eq!(explicit_nil.cons_cdr(), Value::make_float(1.5));

    let in_pixels = builtin_image_size_in_context(&mut eval, vec![spec, Value::T]).unwrap();
    assert_eq!(in_pixels.cons_car(), Value::fixnum(40));
    assert_eq!(in_pixels.cons_cdr(), Value::fixnum(30));
}

#[test]
fn image_request_preserves_first_repeated_numeric_dimensions() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("svg"),
        Value::keyword("file"),
        Value::string("/tmp/repeated-image-dimensions.svg"),
        Value::keyword("height"),
        Value::fixnum(10),
        Value::keyword("height"),
        Value::fixnum(20),
        Value::keyword("width"),
        Value::fixnum(20),
        Value::keyword("width"),
        Value::fixnum(40),
    ]);

    // GNU image.c:image_spec_value selects the first occurrence before
    // compute_image_size interprets it; SVG's validator permits these keys.
    let request =
        standalone_image_resolve_request_from_spec(&spec, ImageScaleEnvironment::default(), (0, 0))
            .expect("SVG request with repeated generic dimensions");

    assert_eq!(
        request.size,
        ImageSizeSpec::new(AxisSize::Exact(20), AxisSize::Exact(10)),
    );
}

#[test]
fn image_request_ignores_uninterned_dimension_key_lookalikes() {
    crate::test_utils::init_test_tracing();
    let height = Value::keyword("height");
    let lookalike = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol(":height"));
    assert_ne!(height, lookalike);

    for (label, heights) in [
        ("lookalike first", [(lookalike, 20), (height, 10)]),
        ("lookalike last", [(height, 10), (lookalike, 20)]),
    ] {
        let mut items = vec![
            Value::symbol("image"),
            Value::keyword("type"),
            Value::symbol("svg"),
            Value::keyword("file"),
            Value::string("/tmp/image-dimension-key-identity.svg"),
            Value::keyword("width"),
            Value::fixnum(20),
        ];
        for (key, value) in heights {
            items.extend([key, Value::fixnum(value)]);
        }
        let spec = Value::list(items);
        let request = standalone_image_resolve_request_from_spec(
            &spec,
            ImageScaleEnvironment::default(),
            (0, 0),
        )
        .expect("SVG request with a canonical height and an unrelated symbol");

        assert_eq!(
            request.size,
            ImageSizeSpec::new(AxisSize::Exact(20), AxisSize::Exact(10)),
            "{label}",
        );
    }
}

#[test]
fn image_spec_parse_reduces_rotation_to_a_quarter_turn() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("file"),
        Value::string("/tmp/x.png"),
        Value::keyword("rotation"),
        Value::fixnum(90),
    ]);
    let request =
        standalone_image_resolve_request_from_spec(&spec, ImageScaleEnvironment::default(), (0, 0))
            .expect("valid image spec");
    assert_eq!(request.rotation, ImageRotation::Quarter);
}

#[test]
fn image_spec_parses_frame_index_into_a_dedicated_type() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("gif"),
        Value::keyword("file"),
        Value::string("/tmp/animated.gif"),
        Value::keyword("index"),
        Value::fixnum(7),
    ]);

    let request =
        standalone_image_resolve_request_from_spec(&spec, ImageScaleEnvironment::default(), (0, 0))
            .expect("valid image spec");

    assert_eq!(request.frame, ImageFrameIndex::new(7));
}

#[test]
fn image_spec_parses_gnu_mask_intent_into_a_closed_policy() {
    crate::test_utils::init_test_tracing();
    let request_for = |key: &'static str, value: Value| {
        let spec = Value::list(vec![
            Value::symbol("image"),
            Value::keyword("type"),
            Value::symbol("png"),
            Value::keyword("file"),
            Value::string("/tmp/x.png"),
            Value::keyword(key),
            value,
        ]);
        standalone_image_resolve_request_from_spec(&spec, ImageScaleEnvironment::default(), (0, 0))
            .expect("valid image spec")
            .mask
    };

    assert_eq!(request_for("mask", Value::NIL), ImageMaskPolicy::Suppress);
    assert_eq!(
        request_for("mask", Value::symbol("heuristic")),
        ImageMaskPolicy::Heuristic(ImageHeuristicMask::FourCorners)
    );
    assert_eq!(
        request_for(
            "mask",
            Value::list(vec![
                Value::symbol("heuristic"),
                Value::list(vec![
                    Value::fixnum(0xffff),
                    Value::fixnum(0x8000),
                    Value::fixnum(0),
                ]),
            ]),
        ),
        ImageMaskPolicy::Heuristic(ImageHeuristicMask::Rgb16([0xffff, 0x8000, 0]))
    );
    assert_eq!(
        request_for("heuristic-mask", Value::T),
        ImageMaskPolicy::Heuristic(ImageHeuristicMask::FourCorners)
    );

    let legacy_precedence = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("file"),
        Value::string("/tmp/x.png"),
        Value::keyword("mask"),
        Value::NIL,
        Value::keyword("heuristic-mask"),
        Value::T,
    ]);
    assert_eq!(
        standalone_image_resolve_request_from_spec(
            &legacy_precedence,
            ImageScaleEnvironment::default(),
            (0, 0),
        )
        .expect("valid image spec")
        .mask,
        ImageMaskPolicy::Heuristic(ImageHeuristicMask::FourCorners),
        "GNU's legacy non-nil :heuristic-mask takes precedence over :mask",
    );
}

/// GNU's `Fimage_size` calls `lookup_image (f, spec, -1)`, and `lookup_image`
/// maps a negative face id to `DEFAULT_FACE_ID` and keys the image cache on
/// THAT face's foreground/background (image.c: `search_image_cache` compares
/// `img->face_foreground`/`face_background`).
///
/// Neomacs hardcoded black colors here while the layout engine
/// built its request from the resolved face, so one image spec produced two
/// different cache keys — two catalog entries, two decodes and two GPU
/// textures for the same file.
#[test]
fn image_request_uses_the_default_face_colors_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut table = FaceTable::new();
    let mut default = table.resolve("default");
    default.foreground = Some(Color::rgb(0x11, 0x22, 0x33));
    default.background = Some(Color::rgb(0x44, 0x55, 0x66));
    table.define("default", default);

    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("png"),
        Value::keyword("file"),
        Value::string("/tmp/x.png"),
    ]);
    let request = standalone_image_resolve_request_from_spec(
        &spec,
        ImageScaleEnvironment::default(),
        table.default_face_colors(),
    )
    .expect("valid image spec");

    assert_eq!(request.colors.foreground().rgb24(), 0x00112233);
    assert_eq!(request.colors.background().rgb24(), 0x00445566);
}

// -----------------------------------------------------------------------
// Image failures in *Messages*
// -----------------------------------------------------------------------

/// A catalog the evaluator can ask for failures that a display path observed.
struct FailingImageDisplayHost {
    pending: Mutex<Vec<ImageDiagnostic>>,
    lookups: Mutex<usize>,
}

impl FailingImageDisplayHost {
    fn new(pending: Vec<ImageDiagnostic>) -> Self {
        Self {
            pending: Mutex::new(pending),
            lookups: Mutex::new(0),
        }
    }
}

impl DisplayHost for FailingImageDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        Some(self)
    }
}

impl ImageCatalog for FailingImageDisplayHost {
    fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        *self.lookups.lock().expect("lookup count") += 1;
        ImageLookup::Failed(
            PendingImage::new(test_image_load(9), ImageLayoutExtent::new(8, 8))
                .failed(ImageDiagnostic::InvalidSize),
        )
    }

    fn take_pending_diagnostics(&self) -> Vec<String> {
        self.pending
            .lock()
            .expect("pending diagnostics")
            .drain(..)
            .map(|diagnostic| diagnostic.message())
            .collect()
    }
}

fn messages_text(eval: &Context) -> String {
    eval.edit
        .buffers
        .find_buffer_by_name("*Messages*")
        .map(|id| {
            eval.edit
                .buffers
                .get(id)
                .map(|buffer| buffer.buffer_string())
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

/// What a failed image puts in `*Messages*`, character for character.
///
/// GNU's `vadd_to_log` runs every `image_error` through `Fformat_message`, so
/// the grave accents of `src/image.c`'s string literals reach a user as `‘…’`.
/// Dropping that step would leave a line that differs from GNU's in exactly
/// the characters a reader would notice first.
#[test]
fn a_failed_image_reaches_messages_with_gnus_quoting() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // This fixture tests GNU curve quoting, independently of the host locale.
    eval.obarray_mut()
        .set_symbol_value("text-quoting-style", Value::symbol("curve"));
    eval.set_display_host(Box::new(FailingImageDisplayHost::new(vec![
        ImageDiagnostic::FileNotFound {
            file: "/tmp/imgmsg/does-not-exist.png".to_owned(),
        },
        ImageDiagnostic::InvalidSize,
    ])));

    eval.log_pending_image_diagnostics();

    assert_eq!(
        messages_text(&eval),
        "Cannot find image file ‘/tmp/imgmsg/does-not-exist.png’\n\
         Invalid image size (see ‘max-image-size’)\n",
        "GNU 31.1's own lines, with the quotes `Fformat_message` produces"
    );
}

/// A drain drains: the same failure is not logged again by the next call.
#[test]
fn a_drained_failure_is_not_logged_twice() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // This fixture tests GNU curve quoting, independently of the host locale.
    eval.obarray_mut()
        .set_symbol_value("text-quoting-style", Value::symbol("curve"));
    eval.set_display_host(Box::new(FailingImageDisplayHost::new(vec![
        ImageDiagnostic::InvalidSize,
    ])));

    eval.log_pending_image_diagnostics();
    let once = messages_text(&eval);
    eval.log_pending_image_diagnostics();

    assert_eq!(once, "Invalid image size (see ‘max-image-size’)\n");
    assert_eq!(messages_text(&eval), once);
}

/// `message-log-max` is GNU's switch for this, and it switches this off too:
/// the diagnostic goes through the same `message_dolog` as any other message.
#[test]
fn a_nil_message_log_max_silences_image_diagnostics() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.obarray_mut()
        .set_symbol_value("message-log-max", Value::NIL);
    eval.set_display_host(Box::new(FailingImageDisplayHost::new(vec![
        ImageDiagnostic::InvalidSize,
    ])));

    eval.log_pending_image_diagnostics();

    assert_eq!(messages_text(&eval), "");
}

// -----------------------------------------------------------------------
// What an image is called in a failure diagnostic
// -----------------------------------------------------------------------

/// A `:file` image is named by its file, the way GNU's `:file` arms name it
/// (`image_not_found_error`, `src/image.c:8285`).
#[test]
fn a_file_image_is_named_by_its_file() {
    crate::test_utils::init_test_tracing();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("/tmp/missing.png"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let items = list_to_vec(&spec).expect("image spec is a list");
    let identity = image_load_identity(&spec, &items);

    assert_eq!(identity.format(), &ImageFormatName::Png);
    assert_eq!(
        identity.subject(),
        &ImageDiagnosticSubject::File("/tmp/missing.png".to_owned())
    );
}

/// A `:data` image has no file to name, so GNU names the whole specification —
/// through `%s`, which is `princ`, so the string inside it keeps no quotes.
///
/// This is GNU 31.1's own line for the same input, character for character:
/// `(create-image "definitely not an image" 'png t)` then a redisplay gives
/// `Not a PNG image: ‘(image :type png :data definitely not an image :scale
/// default)’`. Printing the specification with `prin1` instead would put
/// quotes around the data and make the line a different one.
#[test]
fn a_data_image_is_named_by_its_princ_printed_specification() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::Data.value(),
        Value::string("definitely not an image"),
        ImageSpecKey::Scale.value(),
        Value::symbol("default"),
    ]);
    let items = list_to_vec(&spec).expect("image spec is a list");
    let identity = image_load_identity(&spec, &items);

    assert_eq!(identity.format(), &ImageFormatName::Png);
    assert_eq!(
        identity.subject().as_str(),
        "(image :type png :data definitely not an image :scale default)"
    );
    assert_eq!(
        identity.wrong_format().message(),
        "Not a PNG image: `(image :type png :data definitely not an image :scale default)'"
    );
}

#[test]
fn image_spec_animation_policy_parses_the_neomacs_extension() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    // The domain is deliberately narrow: `t` opts in at the default
    // sampling ceiling, a positive fixnum sets the ceiling, and anything
    // else (absent, nil, zero, symbols) is the GNU-compatible static
    // frame.
    let data_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\">\
<circle r=\"1\"/></svg>";
    let spec = |animation: Option<Value>| {
        let mut items = vec![
            Value::symbol("image"),
            Value::keyword(":type"),
            Value::symbol("svg"),
            Value::keyword(":data"),
            Value::string(data_svg),
        ];
        if let Some(value) = animation {
            items.push(Value::keyword(":animation"));
            items.push(value);
        }
        Value::list(items)
    };
    let environment = ImageScaleEnvironment::default();
    let colors = (0x000000, 0xffffff);

    let absent = standalone_image_resolve_request_from_spec(&spec(None), environment, colors)
        .expect("spec without :animation resolves");
    assert_eq!(absent.animation, ImageAnimationPolicy::disabled());

    let enabled = standalone_image_resolve_request_from_spec(
        &spec(Some(Value::symbol("t"))),
        environment,
        colors,
    )
    .expect(":animation t resolves");
    assert_eq!(enabled.animation, ImageAnimationPolicy::enabled(None));
    assert_eq!(enabled.animation.fps(), None);

    let capped = standalone_image_resolve_request_from_spec(
        &spec(Some(Value::fixnum(12))),
        environment,
        colors,
    )
    .expect(":animation 12 resolves");
    assert_eq!(capped.animation, ImageAnimationPolicy::enabled(Some(12)));

    let rejected = standalone_image_resolve_request_from_spec(
        &spec(Some(Value::fixnum(0))),
        environment,
        colors,
    )
    .expect(":animation 0 resolves");
    assert_eq!(rejected.animation, ImageAnimationPolicy::disabled());
}

#[test]
fn gif_metadata_keeps_reverse_block_order_and_unibyte_payloads() {
    crate::test_utils::init_test_tracing();
    use neomacs_display_protocol::image::ImageExtensionBlock;
    let metadata = ImageEmbeddedMetadata::gif(
        1,
        vec![
            ImageExtensionBlock {
                function: 254,
                bytes: vec![255, 128],
            },
            ImageExtensionBlock {
                function: 249,
                bytes: vec![1, 10, 0, 0],
            },
        ],
    );
    let value = image_embedded_metadata_to_lisp(&metadata);
    let plist = list_to_vec(&value).unwrap();
    assert_eq!(plist[0], Value::symbol("delay"));
    assert_eq!(plist[1].as_float(), Some(0.1));
    assert_eq!(plist[2], Value::symbol("extension-data"));
    let blocks = list_to_vec(&plist[3]).unwrap();
    assert_eq!(blocks[0], Value::fixnum(249));
    assert_eq!(blocks[2], Value::fixnum(254));
    for (index, bytes) in [(1, &[1, 10, 0, 0][..]), (3, &[255, 128][..])] {
        let string = blocks[index].as_lisp_string().unwrap();
        assert!(!string.is_multibyte());
        assert_eq!(string.as_bytes(), bytes);
    }
}

struct SyncOutcomeImageDisplayHost {
    mode: SyncOutcomeMode,
    pending: Mutex<Vec<ImageDiagnostic>>,
}

#[derive(Clone)]
enum SyncOutcomeMode {
    LoadFailed {
        diagnostic: ImageDiagnostic,
        embedded: ImageEmbeddedMetadata,
    },
    TimedOut,
}

impl SyncOutcomeImageDisplayHost {
    fn load_failed(diagnostic: ImageDiagnostic) -> Self {
        Self {
            mode: SyncOutcomeMode::LoadFailed {
                diagnostic,
                embedded: ImageEmbeddedMetadata::EMPTY,
            },
            pending: Mutex::new(Vec::new()),
        }
    }

    fn load_failed_with_metadata(
        diagnostic: ImageDiagnostic,
        embedded: ImageEmbeddedMetadata,
    ) -> Self {
        Self {
            mode: SyncOutcomeMode::LoadFailed {
                diagnostic,
                embedded,
            },
            pending: Mutex::new(Vec::new()),
        }
    }

    fn timed_out() -> Self {
        Self {
            mode: SyncOutcomeMode::TimedOut,
            pending: Mutex::new(Vec::new()),
        }
    }
}

impl DisplayHost for SyncOutcomeImageDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_image_sync(
        &self,
        request: &ImageResolveRequest,
        _limit: ImageSizeLimit,
        _timeout: std::time::Duration,
    ) -> ImageSyncResolution {
        match &self.mode {
            SyncOutcomeMode::LoadFailed {
                diagnostic,
                embedded,
            } => {
                self.pending
                    .lock()
                    .expect("pending diagnostics")
                    .push(diagnostic.clone());
                ImageSyncResolution::LoadFailed(
                    PendingImage::new(test_image_load(9), ImageLayoutExtent::new(1, 1))
                        .failed_with(diagnostic.clone(), request.failed_extent, embedded.clone()),
                )
            }
            SyncOutcomeMode::TimedOut => ImageSyncResolution::TimedOut {
                image_id: ImageId::new(1),
            },
        }
    }

    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        Some(self)
    }
}

impl ImageCatalog for SyncOutcomeImageDisplayHost {
    fn lookup(&self, request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        let (diagnostic, embedded) = match &self.mode {
            SyncOutcomeMode::LoadFailed {
                diagnostic,
                embedded,
            } => (diagnostic.clone(), embedded.clone()),
            SyncOutcomeMode::TimedOut => {
                (ImageDiagnostic::NotDrawable, ImageEmbeddedMetadata::EMPTY)
            }
        };
        ImageLookup::Failed(
            PendingImage::new(test_image_load(9), ImageLayoutExtent::new(1, 1)).failed_with(
                diagnostic,
                request.failed_extent,
                embedded,
            ),
        )
    }

    fn take_pending_diagnostics(&self) -> Vec<String> {
        self.pending
            .lock()
            .expect("pending diagnostics")
            .drain(..)
            .map(|diagnostic| diagnostic.message())
            .collect()
    }
}

/// GNU `lookup_image` (`src/image.c:3568-3583`) + `Fimage_size` / `Fimage_mask_p`
/// / `Fimage_metadata` (`src/image.c:1655-1733`): a failed decode does not
/// signal; `image-size` returns `(30 . 30)` or explicit fixnum `:width`/`:height`
/// without margins/relief/scale, `image-mask-p` / `image-metadata` /
/// `neomacs-image-extent` return nil, and each query logs its diagnostic.
#[test]
fn failed_image_queries_return_gnu_placeholder_and_log_diagnostics() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.obarray_mut()
        .set_symbol_value("text-quoting-style", Value::symbol("curve"));
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.char_width = 8.0;
        frame.char_height = 16.0;
    }
    eval.set_display_host(Box::new(SyncOutcomeImageDisplayHost::load_failed(
        ImageDiagnostic::FileNotFound {
            file: "/nonexistent/missing-837.png".to_owned(),
        },
    )));

    let make_spec = |extra: Vec<Value>| {
        let mut items = vec![
            Value::symbol("image"),
            Value::keyword("type"),
            Value::symbol("png"),
            Value::keyword("file"),
            Value::string("/nonexistent/missing-837.png"),
        ];
        items.extend(extra);
        Value::list(items)
    };

    let base = make_spec(vec![]);
    let px = builtin_image_size_in_context(&mut eval, vec![base, Value::T]).unwrap();
    assert_eq!(px.cons_car(), Value::fixnum(30));
    assert_eq!(px.cons_cdr(), Value::fixnum(30));
    assert_eq!(
        messages_text(&eval),
        "Cannot find image file ‘/nonexistent/missing-837.png’\n"
    );

    let ch = builtin_image_size_in_context(&mut eval, vec![base]).unwrap();
    assert_eq!(ch.cons_car(), Value::make_float(30.0 / 8.0));
    assert_eq!(ch.cons_cdr(), Value::make_float(30.0 / 16.0));
    assert_eq!(
        messages_text(&eval),
        "Cannot find image file ‘/nonexistent/missing-837.png’ [2 times]\n"
    );

    assert_eq!(
        builtin_image_mask_p_in_context(&mut eval, vec![base]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        builtin_image_metadata_in_context(&mut eval, vec![base]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        builtin_neomacs_image_extent_in_context(&mut eval, vec![base]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        messages_text(&eval),
        "Cannot find image file ‘/nonexistent/missing-837.png’ [5 times]\n"
    );

    // Explicit fixnum :width/:height override DEFAULT_IMAGE_WIDTH/HEIGHT (including 0 and negative).
    let w50 = make_spec(vec![Value::keyword("width"), Value::fixnum(50)]);
    let sz = builtin_image_size_in_context(&mut eval, vec![w50, Value::T]).unwrap();
    assert_eq!(
        (sz.cons_car(), sz.cons_cdr()),
        (Value::fixnum(50), Value::fixnum(30))
    );

    let h70 = make_spec(vec![Value::keyword("height"), Value::fixnum(70)]);
    let sz = builtin_image_size_in_context(&mut eval, vec![h70, Value::T]).unwrap();
    assert_eq!(
        (sz.cons_car(), sz.cons_cdr()),
        (Value::fixnum(30), Value::fixnum(70))
    );

    let zero = make_spec(vec![
        Value::keyword("width"),
        Value::fixnum(0),
        Value::keyword("height"),
        Value::fixnum(0),
    ]);
    let sz = builtin_image_size_in_context(&mut eval, vec![zero, Value::T]).unwrap();
    assert_eq!(
        (sz.cons_car(), sz.cons_cdr()),
        (Value::fixnum(0), Value::fixnum(0))
    );
    let sz_ch = builtin_image_size_in_context(&mut eval, vec![zero]).unwrap();
    assert_eq!(
        (sz_ch.cons_car(), sz_ch.cons_cdr()),
        (Value::make_float(0.0), Value::make_float(0.0))
    );

    let neg = make_spec(vec![
        Value::keyword("width"),
        Value::fixnum(-5),
        Value::keyword("height"),
        Value::fixnum(-7),
    ]);
    let sz = builtin_image_size_in_context(&mut eval, vec![neg, Value::T]).unwrap();
    assert_eq!(
        (sz.cons_car(), sz.cons_cdr()),
        (Value::fixnum(-5), Value::fixnum(-7))
    );

    // Non-fixnum :width (float, string) and duplicate :width after a non-fixnum
    // fall back to 30, matching GNU `image_spec_value` + `FIXNUMP`.
    let non_fixnum = make_spec(vec![
        Value::keyword("width"),
        Value::make_float(40.5),
        Value::keyword("width"),
        Value::fixnum(99),
        Value::keyword("height"),
        Value::string("70"),
    ]);
    let sz = builtin_image_size_in_context(&mut eval, vec![non_fixnum, Value::T]).unwrap();
    assert_eq!(
        (sz.cons_car(), sz.cons_cdr()),
        (Value::fixnum(30), Value::fixnum(30))
    );

    // Margins, relief, scale, and max-width/max-height are skipped when load_failed_p.
    let attrs = make_spec(vec![
        Value::keyword("margin"),
        Value::fixnum(10),
        Value::keyword("relief"),
        Value::fixnum(4),
        Value::keyword("scale"),
        Value::make_float(2.0),
        Value::keyword("max-width"),
        Value::fixnum(10),
        Value::keyword("max-height"),
        Value::fixnum(10),
    ]);
    let sz = builtin_image_size_in_context(&mut eval, vec![attrs, Value::T]).unwrap();
    assert_eq!(
        (sz.cons_car(), sz.cons_cdr()),
        (Value::fixnum(30), Value::fixnum(30))
    );

    // Partial metadata captured before failure (GNU multi-page TIFF `(count N)`,
    // `src/image.c:9570-9580`) surfaces through `image-metadata`.
    eval.set_display_host(Box::new(
        SyncOutcomeImageDisplayHost::load_failed_with_metadata(
            ImageDiagnostic::NotDrawable,
            ImageEmbeddedMetadata::pages(3),
        ),
    ));
    let meta = builtin_image_metadata_in_context(&mut eval, vec![base]).unwrap();
    assert_eq!(
        list_to_vec(&meta).unwrap(),
        vec![Value::symbol("count"), Value::fixnum(3)]
    );

    // A typed TimedOut still signals rather than pretending 30x30.
    eval.set_display_host(Box::new(SyncOutcomeImageDisplayHost::timed_out()));
    assert!(builtin_image_size_in_context(&mut eval, vec![base, Value::T]).is_err());
    assert!(builtin_image_mask_p_in_context(&mut eval, vec![base]).is_err());
    assert!(builtin_image_metadata_in_context(&mut eval, vec![base]).is_err());
}

#[test]
fn webp_metadata_publishes_delay_before_count_like_gnu() {
    crate::test_utils::init_test_tracing();
    let value = image_embedded_metadata_to_lisp(&ImageEmbeddedMetadata::webp(
        2,
        ImageFrameDelay::milliseconds(20, 1).unwrap(),
    ));
    assert_eq!(
        list_to_vec(&value).unwrap(),
        vec![
            Value::symbol("delay"),
            Value::make_float(0.02),
            Value::symbol("count"),
            Value::fixnum(2),
        ]
    );
}

#[test]
fn image_size_resolves_font_relative_svg_dimensions_on_first_query() {
    crate::test_utils::init_test_tracing();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
    frame.set_window_system(Some(Value::symbol("neo")));
    frame.font_pixel_size = 15.0;
    frame.char_width = 8.0;
    frame.char_height = 16.0;
    eval.set_display_host(Box::new(RecordingImageDisplayHost {
        requests: Arc::clone(&requests),
        fixed_size: Some((38, 19)),
        ..Default::default()
    }));
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::keyword("type"),
        Value::symbol("svg"),
        Value::keyword("data"),
        Value::string(r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32"/>"#),
        Value::keyword("height"),
        Value::cons(Value::make_float(1.25), Value::symbol("em")),
        Value::keyword("max-width"),
        Value::cons(Value::fixnum(6), Value::symbol("cw")),
    ]);
    for _ in 0..2 {
        let result = builtin_image_size_in_context(&mut eval, vec![spec, Value::T]).unwrap();
        assert_eq!(result, Value::cons(Value::fixnum(38), Value::fixnum(19)));
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_eq!(
            request.size,
            ImageSizeSpec::new(AxisSize::AtMost(48), AxisSize::Exact(19))
        );
    }
}

#[test]
fn image_spec_ignores_unknown_non_utf8_symbol_keys() {
    crate::test_utils::init_test_tracing();
    let name = neovm_value::heap_types::LispString::from_unibyte(vec![0xff]);
    let unknown = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol_lisp_string(
        &name,
    ));
    let spec = Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("image.png"),
        unknown,
        Value::NIL,
    ]);
    assert!(
        is_image_spec(&spec),
        "unknown symbol names need not be UTF-8"
    );
}

#[test]
fn image_spec_raw_validation_uses_c_string_symbol_name_prefixes() {
    crate::test_utils::init_test_tracing();
    let file_nul = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol(":file\0suffix"));
    let type_nul = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol(":type\0suffix"));
    let base = vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("image.png"),
    ];
    for (key, value) in [
        (file_nul, Value::string("other.png")),
        (type_nul, Value::symbol("png")),
        (Value::fixnum(3), Value::NIL),
    ] {
        let mut items = base.clone();
        items.extend([key, value]);
        assert!(!is_image_spec(&Value::list(items)));
    }
    // Raw format validation recognizes the :file prefix, independently of
    // image_spec_value's EQ lookup. No image load is requested by imagep.
    assert!(is_image_spec(&Value::list(vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("png"),
        file_nul,
        Value::string("image.png"),
    ])));
    // valid_image_p's initial QCtype dispatch is still exact identity.
    assert!(!is_image_spec(&Value::list(vec![
        Value::symbol("image"),
        type_nul,
        Value::symbol("png"),
        ImageSpecKey::File.value(),
        Value::string("image.png"),
    ])));
}

#[test]
fn image_spec_requires_original_type_keyword() {
    crate::test_utils::init_test_tracing();
    let namesake = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol(":type"));
    let spec = Value::list(vec![
        Value::symbol("image"),
        namesake,
        Value::symbol("png"),
        ImageSpecKey::Data.value(),
        Value::string("bytes"),
    ]);
    assert!(
        !is_image_spec(&spec),
        "valid_image_p dispatches by EQ QCtype"
    );
}

#[test]
fn image_spec_rejects_every_recognized_png_and_xpm_duplicate() {
    crate::test_utils::init_test_tracing();
    // GNU image.c png_format:7985 and xpm_format:5477; raw name-based
    // validation is independent of first-EQ-key property selection.
    for kind in ["png", "xpm"] {
        for name in [
            ":type",
            ":file",
            ":data",
            ":ascent",
            ":margin",
            ":relief",
            ":conversion",
            ":heuristic-mask",
            ":mask",
            ":background",
            ":color-symbols",
        ] {
            if kind == "png" && name == ":color-symbols" {
                continue;
            }
            let value = match name {
                ":type" => Value::symbol(kind),
                ":file" | ":data" => Value::string("bytes"),
                ":ascent" => Value::fixnum(50),
                ":margin" | ":relief" => Value::fixnum(0),
                _ => Value::NIL,
            };
            let source = if name == ":file" { ":file" } else { ":data" };
            let mut items = vec![
                Value::symbol("image"),
                ImageSpecKey::Type.value(),
                Value::symbol(kind),
                Value::keyword(source),
                Value::string("bytes"),
            ];
            if name != ":type" && name != source {
                items.extend([Value::keyword(name), value]);
            }
            let single = Value::list(items.clone());
            assert!(is_image_spec(&single), "{kind} single {name}");
            for duplicate in [
                Value::keyword(name),
                Value::from_sym_id(neovm_value::intern::make_uninterned_symbol(name)),
            ] {
                let mut repeated = items.clone();
                repeated.extend([duplicate, value]);
                assert!(
                    !is_image_spec(&Value::list(repeated)),
                    "{kind} duplicate {name}"
                );
            }
        }
    }
}

#[test]
fn image_spec_allows_duplicate_keys_outside_its_format_table() {
    crate::test_utils::init_test_tracing();
    for (kind, names) in [
        (
            "png",
            &[":height", ":width", ":scale", ":color-symbols"][..],
        ),
        ("xpm", &[":height", ":width", ":scale"][..]),
        ("jpeg", &[":conversion"][..]),
        ("tiff", &[":conversion"][..]),
    ] {
        for name in names {
            let spec = Value::list(vec![
                Value::symbol("image"),
                ImageSpecKey::Type.value(),
                Value::symbol(kind),
                ImageSpecKey::Data.value(),
                Value::string("bytes"),
                Value::keyword(name),
                Value::NIL,
                Value::keyword(name),
                Value::fixnum(10),
            ]);
            assert!(
                is_image_spec(&spec),
                "{kind} ignores unknown validation key {name}"
            );
        }
    }
}

#[test]
fn image_request_preserves_present_nil_height_before_later_number() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    let items = vec![
        Value::symbol("image"),
        ImageSpecKey::Type.value(),
        Value::symbol("svg"),
        ImageSpecKey::Data.value(),
        Value::string("<svg/>"),
        ImageSpecKey::Width.value(),
        Value::fixnum(20),
        ImageSpecKey::Height.value(),
        Value::NIL,
        ImageSpecKey::Height.value(),
        Value::fixnum(10),
    ];
    assert_eq!(
        image_spec_properties(&items).find(|(key, _)| *key == ImageSpecKey::Height),
        Some((ImageSpecKey::Height, Value::NIL))
    );
    let request = standalone_image_resolve_request_from_spec(
        &Value::list(items),
        ImageScaleEnvironment::default(),
        (0, 0),
    )
    .expect("SVG image request");
    assert_eq!(
        request.size,
        ImageSizeSpec::new(AxisSize::Exact(20), AxisSize::Native)
    );
}

#[test]
fn image_spec_duplicate_names_follow_each_other_supported_format_table() {
    crate::test_utils::init_test_tracing();
    // Additional GNU tables: SVG11699, WebP10388, GIF9653, TIFF9217,
    // JPEG8649, PBM7502, XBM4614. JPEG/TIFF spell :conversions in GNU.
    for (kind, name, value) in [
        ("svg", ":css", Value::string("svg {}")),
        (
            "svg",
            ":base-uri",
            Value::string("https://example.invalid/"),
        ),
        ("webp", ":index", Value::fixnum(0)),
        ("gif", ":index", Value::fixnum(0)),
        ("tiff", ":conversions", Value::NIL),
        ("jpeg", ":conversions", Value::NIL),
        ("pbm", ":foreground", Value::NIL),
        ("xbm", ":stride", Value::fixnum(4)),
        ("xbm", ":data-width", Value::fixnum(4)),
        ("xbm", ":data-height", Value::fixnum(4)),
    ] {
        let mut items = vec![
            Value::symbol("image"),
            ImageSpecKey::Type.value(),
            Value::symbol(kind),
            ImageSpecKey::File.value(),
            Value::string("image.file"),
            Value::keyword(name),
            value,
        ];
        assert!(
            is_image_spec(&Value::list(items.clone())),
            "single {kind} {name}"
        );
        items.extend([Value::keyword(name), value]);
        assert!(
            !is_image_spec(&Value::list(items)),
            "duplicate {kind} {name}"
        );
    }
}
