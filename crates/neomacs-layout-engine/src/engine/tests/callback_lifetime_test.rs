//! Lisp run by redisplay may replace any definition the layout is using and
//! then collect. What the layout still holds must stay alive (issue #1763).
use super::*;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphType};
use neovm_core::emacs_core::Context;
use neovm_core::emacs_core::value::Value;
use neovm_core::window::FrameId;

/// A graphical frame, after SETUP. `callback-lifetime-run` evaluates
/// ON_CALLBACK and collects. Reading a string that the collection freed panics.
fn graphical_frame(setup: &str, on_callback: &str) -> (Context, FrameId) {
    let mut context = neovm_core::emacs_core::eval_hook_installers::new_context();
    let source = context.buffer_manager().current_buffer().unwrap().id();
    context
        .buffer_manager_mut()
        .get_mut(source)
        .unwrap()
        .insert(&"some text\n".repeat(6));
    let frame = context
        .frame_manager_mut()
        .create_frame("callback-lifetime", 400, 160, source);
    context
        .frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_window_system(Some(Value::symbol("x")));
    context
        .eval_str(&format!(
            r#"(progn
                 (setq mode-line-format nil header-line-format nil tab-line-format nil
                       fontification-functions nil
                       callback-lifetime-calls 0)
                 (fset 'callback-lifetime-run
                       (lambda ()
                         (setq callback-lifetime-calls (1+ callback-lifetime-calls))
                         {on_callback}
                         (garbage-collect)))
                 {setup}
                 (goto-char 1) (set-window-start nil 1 t))"#
        ))
        .unwrap();
    context.sync_runtime_faces_for_frame(frame);
    (context, frame)
}

fn lay_out(context: &mut Context, frame: FrameId) -> LayoutEngine {
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(context, frame);
    assert!(
        context
            .eval_str("callback-lifetime-calls")
            .unwrap()
            .as_fixnum()
            .is_some_and(|calls| calls > 0),
        "redisplay ran the callback"
    );
    engine
}

fn rows_of_role(engine: &LayoutEngine, role: GlyphRowRole) -> Vec<String> {
    engine
        .last_frame_display_state
        .as_ref()
        .expect("the layout publishes the frame")
        .state()
        .window_matrices
        .iter()
        .flat_map(|entry| entry.matrix.rows.iter())
        .filter(|row| row.enabled && row.role == role)
        .map(|row| {
            row.glyphs[GlyphArea::Text.index()]
                .iter()
                .filter_map(|glyph| match glyph.glyph_type {
                    GlyphType::Char { ch } => Some(ch),
                    _ => None,
                })
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .filter(|text| !text.is_empty())
        .collect()
}

/// The resolver of a graphical frame outlives the face definitions it was made
/// from: Lisp that redisplay runs redefines a face, something installs the new
/// definitions, and a collection follows.
#[test]
fn graphical_resolver_reads_its_own_definitions_after_their_collection() {
    let (mut context, frame) = graphical_frame(
        r#"(internal-make-lisp-face 'callback-lifetime-face)
           (internal-set-lisp-face-attribute
            'callback-lifetime-face :family (concat "Old" "Family") 0)"#,
        r#"(internal-set-lisp-face-attribute
            'callback-lifetime-face :family (concat "New" "Family") 0)"#,
    );
    let mut engine = LayoutEngine::new_without_font_metrics();
    let inputs = engine
        .prepare_frame_font_inputs(&mut context, frame)
        .expect("a live frame");
    let resolver = engine
        .realize_frame_fonts(&mut context, frame, &inputs)
        .resolver;

    context.eval_str("(callback-lifetime-run)").unwrap();
    assert!(context.sync_runtime_faces_for_frame(frame));
    context.eval_str("(garbage-collect)").unwrap();

    let face = resolver.resolve_named_face("callback-lifetime-face");
    assert_eq!(face.font_family.to_string(), "OldFamily");
}

/// GNU `handle_line_prefix` reads the variable at each row
/// (src/xdisp.c:25189-25201), so rows after the change show the new prefix.
#[test]
fn line_prefix_replaced_inside_the_body_shows_on_the_following_rows() {
    let (mut context, frame) = graphical_frame(
        r#"(setq line-prefix (concat "old" "> "))
           (put-text-property 21 22 'display
                              '(when (progn (callback-lifetime-run) nil) . "never"))"#,
        r#"(setq line-prefix (concat "new" "> "))"#,
    );
    let engine = lay_out(&mut context, frame);
    let rows = rows_of_role(&engine, GlyphRowRole::Text);
    assert_eq!(rows[3..6], ["new> some text"; 3], "{rows:?}");
}
