//! Font selection observed through the frame published for rendering.
use super::*;

fn circle_fixture() -> (Context, neovm_core::window::FrameId, LayoutEngine) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    install_loadup_unicode_bmp();
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("org-circle-font", 640, 160, buffer_id);
    realize_test_gui_frame(&mut eval, frame_id);
    bind_minibuffer_buffer(&mut eval, frame_id);
    eval.eval_str(
        r#"(progn
          (internal-set-lisp-face-attribute 'default :family
                                          "JetBrainsMono Nerd Font" (selected-frame))
          (setq use-default-font-for-symbols nil)
          (setq font-encoding-alist '(("iso10646-1$" . (unicode-bmp . nil))))
          (set-fontset-font t #x25cb '(nil . "iso10646-1"))
          (insert "** Circle\n○ Plain\n")
          (set (make-local-variable 'face-remapping-alist)
               '((default (:family "Noto Sans CJK SC") default)))
          (put-text-property 2 3 'composition '(1 1 [9675]))
          (put-text-property 1 10 'face '(:weight bold)))"#,
    )
    .expect("Org Superstar's composed heading and buffer-face-mode remapping");
    (
        eval,
        frame_id,
        crate::font::metrics::test_catalog::layout_engine(),
    )
}

fn assert_circle_fonts(
    eval: &mut Context,
    frame_id: neovm_core::window::FrameId,
    engine: &mut LayoutEngine,
    expected: &str,
) {
    engine.layout_frame_rust(eval, frame_id);
    let state = engine.last_frame_display_state.as_ref().unwrap();
    let circles: Vec<_> = state
        .window_matrices
        .iter()
        .flat_map(|window| &window.matrix.rows)
        .flat_map(|row| &row.glyphs[GlyphArea::Text.index()])
        .filter(|glyph| matches!(glyph.glyph_type, GlyphType::Char { ch: '○' }))
        .collect();
    assert_eq!(
        circles.len(),
        2,
        "both the composed star and plain circle must paint"
    );
    for circle in circles {
        let binding = &state.char_fonts[&circle.face_id][&'○'];
        let font = &state.fonts[&binding.resolved_font_id];
        assert_eq!(
            font.family, expected,
            "the renderer must receive the GNU-selected circle font"
        );
    }
}

#[test]
fn composed_circle_uses_buffer_remapped_family_for_unspecified_fontset_rule() {
    let (mut eval, frame_id, mut engine) = circle_fixture();
    // GNU fontset.c:fontset_find_font passes the effective face's lface to
    // font.c:font_find_for_lface. A nil spec family inherits that face family.
    // Verified in GNU GUI with the same composition and remapping, 2026-09-20.
    assert_circle_fonts(&mut eval, frame_id, &mut engine, "Noto Sans CJK SC");
}

#[test]
fn circle_fonts_follow_live_remapping_and_explicit_fontset_overrides() {
    let (mut eval, frame_id, mut engine) = circle_fixture();
    assert_circle_fonts(&mut eval, frame_id, &mut engine, "Noto Sans CJK SC");
    // Reuse the engine: neither a retained row nor a per-character font cache
    // may preserve the old binding when face remapping changes.
    eval.eval_str("(setq face-remapping-alist nil)").unwrap();
    assert_circle_fonts(&mut eval, frame_id, &mut engine, "JetBrainsMono Nerd Font");
    eval.eval_str(
        r#"(setq face-remapping-alist '((default (:family "Noto Sans CJK SC") default)))"#,
    )
    .unwrap();
    assert_circle_fonts(&mut eval, frame_id, &mut engine, "Noto Sans CJK SC");

    // An explicit fontset family still wins over the remapped face family.
    eval.eval_str(r#"(set-fontset-font t #x25cb '("JetBrainsMono Nerd Font" . "iso10646-1"))"#)
        .unwrap();
    assert_circle_fonts(&mut eval, frame_id, &mut engine, "JetBrainsMono Nerd Font");
    eval.eval_str(r#"(set-fontset-font t #x25cb '(nil . "iso10646-1"))"#)
        .unwrap();
    assert_circle_fonts(&mut eval, frame_id, &mut engine, "Noto Sans CJK SC");
}

#[test]
fn circle_fonts_use_inline_family_when_fontset_family_is_unspecified() {
    let (mut eval, frame_id, mut engine) = circle_fixture();
    eval.eval_str(
        r#"(put-text-property 1 (point-max) 'face '(:family "JetBrainsMono Nerd Font"))"#,
    )
    .unwrap();
    assert_circle_fonts(&mut eval, frame_id, &mut engine, "JetBrainsMono Nerd Font");
}

fn install_test_charset(name: &'static str) {
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol(name);
    args[1] = Value::fixnum(1);
    args[2] = Value::vector(vec![Value::fixnum(0), Value::fixnum(255)]);
    args[11] = Value::fixnum(0);
    neovm_core::emacs_core::charset::builtin_define_charset_internal(&args)
        .expect("define test charset");
}

#[test]
fn mixed_charset_property_on_same_face_splits_rendered_char_fonts() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    install_loadup_unicode_bmp();
    install_test_charset("iso-8859-5");
    install_test_charset("koi8-r");
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("charset-split-font", 640, 240, buffer_id);
    realize_test_gui_frame(&mut eval, frame_id);
    bind_minibuffer_buffer(&mut eval, frame_id);
    // Use Cyrillic 'Д' (#x0414), which is covered by both fixture fonts
    // (`JetBrainsMono Nerd Font` and `Noto Sans CJK SC`) and belongs to
    // `iso-8859-5`, `koi8-r`, and `unicode-bmp`.
    // Two fontset entries on the default fontset for ?Д:
    //   1. iso10646-1 -> JetBrainsMono Nerd Font (wins when no `charset` prop)
    //   2. iso8859-5  -> Noto Sans CJK SC (promoted when `charset` resolves to iso-8859-5)
    eval.eval_str(
        r#"(progn
          (internal-set-lisp-face-attribute 'default :family
                                            "DejaVu Sans Mono" (selected-frame))
          (setq use-default-font-for-symbols nil)
          (setq font-encoding-alist
                '(("iso10646-1$" . unicode-bmp)
                  ("iso8859-5$" . iso-8859-5)))
          (setq font-encoding-charset-alist '((koi8-r . iso-8859-5)))
          (set-fontset-font t ?Д '("DejaVu Sans Mono" . "iso10646-1"))
          (set-fontset-font t ?Д '("DejaVu Sans" . "iso8859-5") nil 'append)
          (put 'my-cyr-cat 'charset 'iso-8859-5)
          ;; 1: plain buffer char -> DejaVu Sans Mono
          (insert "Д")
          ;; 2: text property 'charset 'iso-8859-5 -> DejaVu Sans
          (insert (propertize "Д" 'charset 'iso-8859-5))
          ;; 3: overlay 'charset 'iso-8859-5 -> DejaVu Sans
          (let ((p (point)))
            (insert "Д")
            (overlay-put (make-overlay p (point)) 'charset 'iso-8859-5))
          ;; 4: text property 'category -> 'charset 'iso-8859-5 -> DejaVu Sans
          (insert (propertize "Д" 'category 'my-cyr-cat))
          ;; 5: font-encoding-charset-alist remap koi8-r -> iso-8859-5 -> DejaVu Sans
          (insert (propertize "Д" 'charset 'koi8-r))
          ;; 6 & 7: overlay before-string with 'charset on plain anchor -> DejaVu Sans,
          ;;        followed by plain anchor -> DejaVu Sans Mono
          (let ((p (point)))
            (insert "Д")
            (overlay-put (make-overlay p (point)) 'before-string
                         (propertize "Д" 'charset 'iso-8859-5)))
          ;; 8 & 9: plain overlay before-string on 'charset-annotated anchor must NOT inherit
          ;;        anchor's charset -> DejaVu Sans Mono, then anchor -> DejaVu Sans
          (let ((p (point)))
            (insert (propertize "Д" 'charset 'iso-8859-5))
            (overlay-put (make-overlay p (point)) 'before-string "Д"))
          ;; 10: display replacement plain string on 'charset-annotated anchor must NOT inherit
          ;;     anchor's charset -> DejaVu Sans Mono
          (insert (propertize "x" 'charset 'iso-8859-5 'display "Д"))
          ;; 11: display replacement string with 'charset on plain anchor -> DejaVu Sans
          (insert (propertize "y" 'display (propertize "Д" 'charset 'iso-8859-5)))
          (insert "\n"))"#,
    )
    .expect("setup mixed-charset redisplay buffer");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    let state = engine.last_frame_display_state.as_ref().unwrap();
    let results: Vec<(Option<String>, String)> = state
        .window_matrices
        .iter()
        .flat_map(|window| &window.matrix.rows)
        .flat_map(|row| &row.glyphs[GlyphArea::Text.index()])
        .filter(|glyph| matches!(glyph.glyph_type, GlyphType::Char { ch: 'Д' }))
        .map(|glyph| {
            let preferred = state.faces[&glyph.face_id]
                .preferred_charset
                .as_deref()
                .map(str::to_string);
            let binding = &state.char_fonts[&glyph.face_id][&'Д'];
            let family = state.fonts[&binding.resolved_font_id].family.clone();
            (preferred, family)
        })
        .collect();

    let mono = (None, "DejaVu Sans Mono".to_string());
    let alt = (Some("iso-8859-5".to_string()), "DejaVu Sans".to_string());
    assert_eq!(
        results,
        vec![
            mono.clone(), // 1: plain buffer
            alt.clone(),  // 2: text-prop charset
            alt.clone(),  // 3: overlay charset
            alt.clone(),  // 4: category charset
            alt.clone(),  // 5: font-encoding-charset-alist remap
            alt.clone(),  // 6: overlay before-string with charset
            mono.clone(), // 7: plain anchor after before-string
            mono.clone(), // 8: plain overlay before-string on charset anchor
            alt.clone(),  // 9: charset anchor after plain before-string
            mono,         // 10: plain display replacement string on charset anchor
            alt,          // 11: charset display replacement string on plain anchor
        ],
        "each 'Д' must render with the font selected by its own charset property (GNU src/xdisp.c:8714-8733, src/fontset.c:984-1030)"
    );
}

#[test]
fn routed_row_and_live_font_encoding_charset_alist_mutation_split_charset_fonts() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    install_loadup_unicode_bmp();
    install_test_charset("iso-8859-5");
    install_test_charset("koi8-r");
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("charset-routed-and-alist", 640, 240, buffer_id);
    realize_test_gui_frame(&mut eval, frame_id);
    bind_minibuffer_buffer(&mut eval, frame_id);
    // Pure routed row: no display/before-string hazards, only plain text,
    // text-property `'charset`, overlay `'charset`, and a mode-line string with
    // `'charset` remapped via `font-encoding-charset-alist`.
    eval.eval_str(
        r#"(progn
          (internal-set-lisp-face-attribute 'default :family
                                            "DejaVu Sans Mono" (selected-frame))
          (setq use-default-font-for-symbols nil)
          (setq font-encoding-alist
                '(("iso10646-1$" . unicode-bmp)
                  ("iso8859-5$" . iso-8859-5)))
          (setq font-encoding-charset-alist '((koi8-r . iso-8859-5)))
          (set-fontset-font t ?Д '("DejaVu Sans Mono" . "iso10646-1"))
          (set-fontset-font t ?Д '("DejaVu Sans" . "iso8859-5") nil 'append)
          (insert "Д")
          (insert (propertize "Д" 'charset 'koi8-r))
          (let ((p (point)))
            (insert "Д")
            (overlay-put (make-overlay p (point)) 'charset 'iso-8859-5))
          (insert "\n")
          (setq mode-line-format (list "Д" (propertize "Д" 'charset 'koi8-r))))"#,
    )
    .expect("setup routed-row charset buffer");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let collect_row_families =
        |state: &neomacs_display_protocol::glyph_matrix::FrameDisplayState,
         role: neomacs_display_protocol::frame_glyphs::GlyphRowRole| {
            state
                .window_matrices
                .iter()
                .flat_map(|window| &window.matrix.rows)
                .filter(|row| row.role == role)
                .flat_map(|row| &row.glyphs[GlyphArea::Text.index()])
                .filter(|glyph| matches!(glyph.glyph_type, GlyphType::Char { ch: 'Д' }))
                .map(|glyph| {
                    let binding = &state.char_fonts[&glyph.face_id][&'Д'];
                    state.fonts[&binding.resolved_font_id].family.clone()
                })
                .collect::<Vec<_>>()
        };

    engine.layout_frame_rust(&mut eval, frame_id);
    let state = engine.last_frame_display_state.as_ref().unwrap();
    assert_eq!(
        collect_row_families(
            state,
            neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text
        ),
        vec!["DejaVu Sans Mono", "DejaVu Sans", "DejaVu Sans"],
        "routed buffer row must split plain, text-prop, and overlay charset spans"
    );
    assert_eq!(
        collect_row_families(
            state,
            neomacs_display_protocol::frame_glyphs::GlyphRowRole::ModeLine
        ),
        vec!["DejaVu Sans Mono", "DejaVu Sans"],
        "mode-line display string must honor charset property and font-encoding-charset-alist"
    );

    // Clearing `font-encoding-charset-alist` must invalidate retained rows and
    // drop the `koi8-r -> iso-8859-5` promotion on the next layout pass.
    eval.eval_str("(setq font-encoding-charset-alist nil)")
        .unwrap();
    engine.layout_frame_rust(&mut eval, frame_id);
    let state = engine.last_frame_display_state.as_ref().unwrap();
    assert_eq!(
        collect_row_families(
            state,
            neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text
        ),
        vec!["DejaVu Sans Mono", "DejaVu Sans Mono", "DejaVu Sans"],
        "clearing font-encoding-charset-alist must invalidate retained rows"
    );
    assert_eq!(
        collect_row_families(
            state,
            neomacs_display_protocol::frame_glyphs::GlyphRowRole::ModeLine
        ),
        vec!["DejaVu Sans Mono", "DejaVu Sans Mono"],
        "clearing font-encoding-charset-alist must update mode-line charset promotion"
    );
}

#[test]
fn lisp_string_indirect_properties_work_in_overlay_display_and_mode_line() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    install_loadup_unicode_bmp();
    install_test_charset("iso-8859-5");
    let buffer_id = eval.buffer_manager().current_buffer().unwrap().id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("lisp-string-indirect-props", 640, 240, buffer_id);
    realize_test_gui_frame(&mut eval, frame_id);
    bind_minibuffer_buffer(&mut eval, frame_id);
    eval.eval_str(
        r##"(progn
          (internal-set-lisp-face-attribute 'default :family
                                            "DejaVu Sans Mono" (selected-frame))
          (setq use-default-font-for-symbols nil)
          (setq font-encoding-alist
                '(("iso10646-1$" . unicode-bmp)
                  ("iso8859-5$" . iso-8859-5)))
          (set-fontset-font t ?Д '("DejaVu Sans Mono" . "iso10646-1"))
          (set-fontset-font t ?Д '("DejaVu Sans" . "iso8859-5") nil 'append)
          (put 'str-iso5-cat 'charset 'iso-8859-5)
          (put 'aliased-disp-cat 'charset 'iso-8859-5)
          (put 'ml-iso5-cat 'charset 'iso-8859-5)
          (put 'ml-face-cat 'face (list :foreground "#ff0000" :inverse-video nil))
          (make-local-variable 'char-property-alias-alist)
          (setq char-property-alias-alist '((charset my-str-cs) (display my-display)))
          ;; 0: plain buffer 'Д'
          ;; 1: overlay before-string with 'category -> 'str-iso5-cat (promoted)
          ;; 2: plain buffer 'Д' after before-string
          (insert "Д")
          (let ((p (point)))
            (insert "Д")
            (overlay-put (make-overlay p (point)) 'before-string
                         (propertize "Д" 'category 'str-iso5-cat)))
          ;; 3: display replacement string with 'category -> 'str-iso5-cat (promoted)
          (insert (propertize "a" 'display (propertize "Д" 'category 'str-iso5-cat)))
          ;; 4: display replacement string with aliased 'my-str-cs (promoted)
          (insert (propertize "b" 'display (propertize "Д" 'my-str-cs 'iso-8859-5)))
          ;; 5: display replacement string with explicit (charset nil) shadowing category (unpromoted)
          (insert (propertize "c" 'display
                              (propertize "Д" 'charset nil 'category 'str-iso5-cat)))
          ;; 6: aliased display property carrying a category-annotated replacement string (promoted)
          (insert (propertize "d" 'my-display (propertize "Д" 'category 'aliased-disp-cat)))
          (insert "\n")
          (setq mode-line-format
                (list "Д"
                      (propertize "Д" 'category 'ml-iso5-cat)
                      (propertize "M" 'category 'ml-face-cat))))"##,
    )
    .expect("setup indirect string property buffer");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let collect_row_families =
        |state: &neomacs_display_protocol::glyph_matrix::FrameDisplayState,
         role: neomacs_display_protocol::frame_glyphs::GlyphRowRole| {
            state
                .window_matrices
                .iter()
                .flat_map(|window| &window.matrix.rows)
                .filter(|row| row.role == role)
                .flat_map(|row| &row.glyphs[GlyphArea::Text.index()])
                .filter(|glyph| matches!(glyph.glyph_type, GlyphType::Char { ch: 'Д' }))
                .map(|glyph| {
                    let binding = &state.char_fonts[&glyph.face_id][&'Д'];
                    state.fonts[&binding.resolved_font_id].family.clone()
                })
                .collect::<Vec<_>>()
        };
    let mode_line_char_fg = |state: &neomacs_display_protocol::glyph_matrix::FrameDisplayState,
                             target: char| {
        state
            .window_matrices
            .iter()
            .flat_map(|window| &window.matrix.rows)
            .filter(|row| {
                row.role == neomacs_display_protocol::frame_glyphs::GlyphRowRole::ModeLine
            })
            .flat_map(|row| &row.glyphs[GlyphArea::Text.index()])
            .find(|glyph| matches!(glyph.glyph_type, GlyphType::Char { ch } if ch == target))
            .map(|glyph| state.faces[&glyph.face_id].foreground)
    };

    engine.layout_frame_rust(&mut eval, frame_id);
    let state = engine.last_frame_display_state.as_ref().unwrap();
    assert_eq!(
        collect_row_families(
            state,
            neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text
        ),
        vec![
            "DejaVu Sans Mono", // 0: plain
            "DejaVu Sans",      // 1: before-string via category
            "DejaVu Sans Mono", // 2: plain anchor after before-string
            "DejaVu Sans",      // 3: display string via category
            "DejaVu Sans",      // 4: display string via char-property-alias-alist
            "DejaVu Sans Mono", // 5: display string explicit nil shadowing category
            "DejaVu Sans",      // 6: aliased display string via category
        ],
        "overlay before-string and display replacement strings must honor category, aliases, and explicit nil"
    );
    assert_eq!(
        collect_row_families(
            state,
            neomacs_display_protocol::frame_glyphs::GlyphRowRole::ModeLine
        ),
        vec!["DejaVu Sans Mono", "DejaVu Sans"],
        "mode-line string must honor category symbol plist"
    );
    assert_eq!(
        mode_line_char_fg(state, 'M'),
        Some(neomacs_display_protocol::Color::from_pixel(0x00ff_0000)),
        "mode-line category face plist must apply initial foreground"
    );

    // Mutating the mode-line category symbol plist AND editing a category face
    // plist cons cell in place (`setcar`) followed by a mode-line update must
    // miss chrome memo.
    eval.eval_str(
        r##"(progn
          (put 'ml-iso5-cat 'charset nil)
          (setcar (cdr (get 'ml-face-cat 'face)) "#0000ff")
          (force-mode-line-update t))"##,
    )
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame_id);
    let state = engine.last_frame_display_state.as_ref().unwrap();
    assert_eq!(
        collect_row_families(
            state,
            neomacs_display_protocol::frame_glyphs::GlyphRowRole::ModeLine
        ),
        vec!["DejaVu Sans Mono", "DejaVu Sans Mono"],
        "clearing category symbol plist must invalidate mode-line chrome memo"
    );
    assert_eq!(
        mode_line_char_fg(state, 'M'),
        Some(neomacs_display_protocol::Color::from_pixel(0x0000_00ff)),
        "in-place setcar mutation inside a mode-line category plist must invalidate chrome memo"
    );
}
