use super::*;
use neovm_value::intern::intern;

fn new_eval() -> Context {
    Context::new(crate::test_utils::unit_runtime())
}

#[test]
fn uncacheable_never_equals_itself_or_cached() {
    assert_ne!(
        DisplayVarFingerprint::Uncacheable,
        DisplayVarFingerprint::Uncacheable
    );
    assert_ne!(
        DisplayVarFingerprint::Uncacheable,
        DisplayVarFingerprint::Cached(0)
    );
    assert_ne!(
        DisplayVarFingerprint::Cached(0),
        DisplayVarFingerprint::Uncacheable
    );
    assert_eq!(
        DisplayVarFingerprint::Cached(42),
        DisplayVarFingerprint::Cached(42)
    );
    assert_ne!(
        DisplayVarFingerprint::Cached(42),
        DisplayVarFingerprint::Cached(43)
    );
}

#[test]
fn structural_hash_fails_closed_on_cycles_caps_and_unhashable_kinds() {
    let mut eval = new_eval();

    // Cyclic cdr cons spine -> Uncacheable.
    let cyclic_cdr = eval
        .eval_str("(let ((x (list 1 2))) (setcdr (cdr x) x) x)")
        .expect("cyclic cdr");
    assert!(matches!(
        fingerprint_display_var_value(cyclic_cdr),
        DisplayVarFingerprint::Uncacheable
    ));

    // Cyclic car cons -> Uncacheable.
    let cyclic_car = eval
        .eval_str("(let ((x (list nil))) (setcar x x) x)")
        .expect("cyclic car");
    assert!(matches!(
        fingerprint_display_var_value(cyclic_car),
        DisplayVarFingerprint::Uncacheable
    ));

    // Over node cap (list and vector) -> Uncacheable.
    let huge_list = eval
        .eval_str(&format!(
            "(make-list {} 1)",
            DISPLAY_VAR_FINGERPRINT_MAX_NODES + 50
        ))
        .expect("huge list");
    assert!(matches!(
        fingerprint_display_var_value(huge_list),
        DisplayVarFingerprint::Uncacheable
    ));
    let huge_vec = eval
        .eval_str(&format!(
            "(make-vector {} 1)",
            DISPLAY_VAR_FINGERPRINT_MAX_NODES + 50
        ))
        .expect("huge vec");
    assert!(matches!(
        fingerprint_display_var_value(huge_vec),
        DisplayVarFingerprint::Uncacheable
    ));

    // Over nesting depth -> Uncacheable.
    let mut deep_expr = String::from("1");
    for _ in 0..(DISPLAY_VAR_FINGERPRINT_MAX_DEPTH + 4) {
        deep_expr = format!("(vector {deep_expr})");
    }
    let deep = eval.eval_str(&deep_expr).expect("deep vec");
    assert!(matches!(
        fingerprint_display_var_value(deep),
        DisplayVarFingerprint::Uncacheable
    ));

    // Flat proper list longer than MAX_DEPTH but within MAX_NODES stays Cached.
    let flat_list = eval.eval_str("(make-list 64 'x)").expect("flat list");
    assert!(matches!(
        fingerprint_display_var_value(flat_list),
        DisplayVarFingerprint::Cached(_)
    ));

    // Over string-byte cap -> Uncacheable.
    let huge_str = eval
        .eval_str(&format!(
            "(make-string {} ?a)",
            DISPLAY_VAR_FINGERPRINT_MAX_STRING_BYTES + 1
        ))
        .expect("huge string");
    assert!(matches!(
        fingerprint_display_var_value(huge_str),
        DisplayVarFingerprint::Uncacheable
    ));

    // Unhashable/opaque/stateful kinds -> Uncacheable.
    for (label, expr) in [
        ("hash-table", "(make-hash-table)"),
        ("lambda", "(lambda (x) x)"),
        ("marker", "(point-marker)"),
        ("buffer", "(current-buffer)"),
        ("bool-vector", "(make-bool-vector 8 t)"),
    ] {
        let value = eval.eval_str(expr).expect(label);
        assert!(
            matches!(
                fingerprint_display_var_value(value),
                DisplayVarFingerprint::Uncacheable
            ),
            "{label} must fail closed to Uncacheable"
        );
    }

    // Proper list `(a b)` vs dotted pair `(a . b)` must not collide.
    let proper = eval.eval_str("'(a b)").expect("proper");
    let dotted = eval.eval_str("'(a . b)").expect("dotted");
    let fp_proper = fingerprint_display_var_value(proper);
    let fp_dotted = fingerprint_display_var_value(dotted);
    assert!(matches!(fp_proper, DisplayVarFingerprint::Cached(_)));
    assert!(matches!(fp_dotted, DisplayVarFingerprint::Cached(_)));
    assert_ne!(fp_proper, fp_dotted);

    // String text properties and in-place mutation of a property value change
    // the structural fingerprint.
    eval.eval_str(
        "(progn
           (setq dvf--prop-cell (list 'space :width 2))
           (setq dvf--str (copy-sequence \"ab\"))
           (put-text-property 0 2 'display dvf--prop-cell dvf--str))",
    )
    .expect("propertized string");
    let s = eval.eval_str("dvf--str").expect("str");
    let fp_s0 = fingerprint_display_var_value(s);
    eval.eval_str("(setcdr (cdr dvf--prop-cell) (list 5))")
        .expect("mutate prop value");
    let fp_s1 = fingerprint_display_var_value(s);
    assert!(matches!(fp_s0, DisplayVarFingerprint::Cached(_)));
    assert!(matches!(fp_s1, DisplayVarFingerprint::Cached(_)));
    assert_ne!(fp_s0, fp_s1);
}

#[test]
fn destructive_mutations_change_buffer_display_var_fingerprint() {
    let mut eval = new_eval();
    let buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");

    // Startup defaults must be cacheable.
    let baseline = eval.buffer_display_var_fingerprint(buf);
    assert!(
        matches!(baseline, DisplayVarFingerprint::Cached(_)),
        "default buffer display vars must produce Cached, got {baseline:?}"
    );

    // 1. Destructive `delete` on `buffer-invisibility-spec` (head stays eq).
    eval.eval_str("(set (make-local-variable 'buffer-invisibility-spec) (list 'keep 'drop))")
        .expect("init invis");
    let fp_invis_0 = eval.buffer_display_var_fingerprint(buf);
    let head_eq = eval
        .eval_str(
            "(let ((head buffer-invisibility-spec))
               (delete 'drop buffer-invisibility-spec)
               (eq head buffer-invisibility-spec))",
        )
        .expect("delete invis");
    assert!(head_eq.is_truthy(), "head cons cell stays eq under delete");
    let fp_invis_1 = eval.buffer_display_var_fingerprint(buf);
    assert!(matches!(fp_invis_0, DisplayVarFingerprint::Cached(_)));
    assert!(matches!(fp_invis_1, DisplayVarFingerprint::Cached(_)));
    assert_ne!(
        fp_invis_0, fp_invis_1,
        "in-place delete on buffer-invisibility-spec must change fingerprint"
    );

    // 2. Destructive `setcdr` and `setcar` on `face-remapping-alist`.
    eval.eval_str(
        "(set (make-local-variable 'face-remapping-alist) (list (list 'default :height 2.0)))",
    )
    .expect("init face-remap");
    let fp_fr_0 = eval.buffer_display_var_fingerprint(buf);
    eval.eval_str("(setcdr (car face-remapping-alist) '(:height 1.0))")
        .expect("setcdr face-remap");
    let fp_fr_1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_fr_0, fp_fr_1,
        "in-place setcdr on face-remapping-alist must change fingerprint"
    );
    eval.eval_str("(setcar (car face-remapping-alist) 'bold)")
        .expect("setcar face-remap");
    let fp_fr_2 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_fr_1, fp_fr_2,
        "in-place setcar on face-remapping-alist must change fingerprint"
    );

    // 3a. Destructive `aset` on `buffer-display-table` + inner glyph vector.
    eval.eval_str(
        "(progn
           (let ((dt (make-char-table 'display-table)))
             (aset dt ?a (vector ?x ?x))
             (set (make-local-variable 'buffer-display-table) dt)))",
    )
    .expect("init buffer-display-table");
    let fp_bdt_0 = eval.buffer_display_var_fingerprint(buf);
    eval.eval_str("(aset buffer-display-table ?a (vector ?y))")
        .expect("aset buffer-display-table");
    let fp_bdt_1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_bdt_0, fp_bdt_1,
        "in-place aset on buffer-display-table must change fingerprint"
    );
    eval.eval_str("(aset (aref buffer-display-table ?a) 0 ?z)")
        .expect("aset inner vector");
    let fp_bdt_2 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_bdt_1, fp_bdt_2,
        "in-place aset inside buffer-display-table glyph vector must change fingerprint"
    );

    // 3b. Destructive `aset` on `standard-display-table`.
    eval.eval_str(
        "(progn
           (set 'buffer-display-table nil)
           (let ((dt (make-char-table 'display-table)))
             (aset dt ?a (vector ?x ?x))
             (setq standard-display-table dt)))",
    )
    .expect("init standard-display-table");
    let fp_sdt_0 = eval.buffer_display_var_fingerprint(buf);
    eval.eval_str("(aset standard-display-table ?a (vector ?y))")
        .expect("aset standard-display-table");
    let fp_sdt_1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_sdt_0, fp_sdt_1,
        "in-place aset on standard-display-table must change fingerprint"
    );

    // 4. Destructive `setcdr` on `char-property-alias-alist`.
    eval.eval_str(
        "(set (make-local-variable 'char-property-alias-alist) (list (list 'display 'alias-a)))",
    )
    .expect("init char-property-alias-alist");
    let fp_cpa_0 = eval.buffer_display_var_fingerprint(buf);
    eval.eval_str("(setcdr (car char-property-alias-alist) '(alias-b))")
        .expect("setcdr char-property-alias-alist");
    let fp_cpa_1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_cpa_0, fp_cpa_1,
        "in-place setcdr on char-property-alias-alist must change fingerprint"
    );
}

#[test]
fn per_buffer_isolation_and_non_chrome_let_behavior() {
    let mut eval = new_eval();
    let b1 = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");
    let b2 = eval.edit.buffers.create_buffer("*dvf-other*");

    // Local write in b1 must not change b2's fingerprint.
    let fp1_before = eval.buffer_display_var_fingerprint(b1);
    let fp2_before = eval.buffer_display_var_fingerprint(b2);
    eval.eval_str("(set (make-local-variable 'truncate-lines) t)")
        .expect("local truncate-lines in b1");
    assert_ne!(eval.buffer_display_var_fingerprint(b1), fp1_before);
    assert_eq!(
        eval.buffer_display_var_fingerprint(b2),
        fp2_before,
        "buffer-local display-var write in b1 must not perturb b2's fingerprint"
    );

    // Global default write must move b1 (no local) while leaving b2 (with
    // explicit local override) unchanged.
    eval.edit.buffers.set_current(b2);
    eval.eval_str("(set (make-local-variable 'word-wrap) nil)")
        .expect("local word-wrap in b2");
    eval.edit.buffers.set_current(b1);
    let fp1_before_default = eval.buffer_display_var_fingerprint(b1);
    let fp2_before_default = eval.buffer_display_var_fingerprint(b2);
    eval.eval_str("(set-default 'word-wrap t)")
        .expect("set-default word-wrap");
    assert_ne!(
        eval.buffer_display_var_fingerprint(b1),
        fp1_before_default,
        "buffer without local override must see set-default change"
    );
    assert_eq!(
        eval.buffer_display_var_fingerprint(b2),
        fp2_before_default,
        "buffer with explicit local override must keep its fingerprint across set-default"
    );

    // Non-chrome body `let` bind/unwind bumps display_var_change_count as dirty
    // hint and changes fingerprint while bound, without invalidating
    // redisplay_generation.
    let gen_before = eval.redisplay_generation();
    let count_before = eval.display_var_change_count;
    let fp_before_let = eval.buffer_display_var_fingerprint(b1);
    let scope = eval.specpdl.len();
    eval.specbind_resolved(intern("word-wrap"), Value::NIL)
        .expect("let word-wrap");
    assert_eq!(
        eval.redisplay_generation(),
        gen_before,
        "non-chrome body display var let-bind must not invalidate redisplay_generation"
    );
    assert!(eval.display_var_change_count > count_before);
    assert_ne!(eval.buffer_display_var_fingerprint(b1), fp_before_let);
    eval.unbind_to(scope);
    assert_eq!(
        eval.redisplay_generation(),
        gen_before,
        "non-chrome body display var let-unwind must not invalidate redisplay_generation"
    );
    assert_eq!(eval.buffer_display_var_fingerprint(b1), fp_before_let);

    // Chrome format and frame-bar `let` transitions still invalidate redisplay.
    for chrome_var in ["mode-line-format", "tab-bar-button-margin"] {
        let redisplay_gen = eval.redisplay_generation();
        let depth = eval.specpdl.len();
        eval.specbind_resolved(intern(chrome_var), Value::fixnum(2))
            .expect(chrome_var);
        assert!(
            eval.redisplay_generation() > redisplay_gen,
            "{chrome_var} let-bind must still invalidate redisplay_generation"
        );
        let gen_after_bind = eval.redisplay_generation();
        eval.unbind_to(depth);
        assert!(
            eval.redisplay_generation() > gen_after_bind,
            "{chrome_var} let-unwind must still invalidate redisplay_generation"
        );
    }

    // An Uncacheable display var in b1 fails closed for b1 only; b2 remains Cached.
    eval.eval_str("(set (make-local-variable 'face-remapping-alist) (make-hash-table))")
        .expect("uncacheable face-remapping-alist in b1");
    let fp1_uncacheable = eval.buffer_display_var_fingerprint(b1);
    let fp2_still_cached = eval.buffer_display_var_fingerprint(b2);
    assert_ne!(fp1_uncacheable, fp1_uncacheable);
    assert_eq!(fp2_still_cached, fp2_still_cached);
    assert_eq!(fp2_still_cached, fp2_before_default);
}

#[test]
fn f3_composition_function_table_overline_margin_and_bidi_inhibit_bpa() {
    let mut eval = new_eval();
    let buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");

    // 1. `composition-function-table` stays Cached even with callable/regex
    // entries (CharTableIdentityAndTick) and changes on `set-char-table-range`
    // and `aset`.
    eval.eval_str(
        "(let ((ct (make-char-table nil)))
           (aset ct ?a (list (vector \"ab\" 0 (lambda (&rest _) nil))))
           (setq composition-function-table ct))",
    )
    .expect("init composition-function-table");
    let fp_cft_0 = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(
        fp_cft_0, fp_cft_0,
        "composition-function-table with lambda entries must remain Cached"
    );

    eval.eval_str("(set-char-table-range composition-function-table '(?a . ?c) nil)")
        .expect("set-char-table-range on composition-function-table");
    let fp_cft_1 = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(fp_cft_1, fp_cft_1);
    assert_ne!(
        fp_cft_0, fp_cft_1,
        "set-char-table-range on composition-function-table must move fingerprint"
    );

    eval.eval_str("(aset composition-function-table ?z (list (vector \"zz\" 0 'ignore)))")
        .expect("aset on composition-function-table");
    let fp_cft_2 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_cft_1, fp_cft_2,
        "aset on composition-function-table must move fingerprint"
    );

    // 2. `overline-margin` (StructuralValue) moves fingerprint without
    // invalidating `redisplay_generation` on `let`.
    let fp_om_0 = eval.buffer_display_var_fingerprint(buf);
    let gen_before = eval.redisplay_generation();
    let scope = eval.specpdl.len();
    eval.specbind_resolved(intern("overline-margin"), Value::fixnum(4))
        .expect("let overline-margin");
    assert_eq!(eval.redisplay_generation(), gen_before);
    assert_ne!(eval.buffer_display_var_fingerprint(buf), fp_om_0);
    eval.unbind_to(scope);
    assert_eq!(eval.buffer_display_var_fingerprint(buf), fp_om_0);

    // 3. `bidi-inhibit-bpa` (TruthyOnly) moves fingerprint on nil <-> non-nil,
    // stays Cached even for an unhashable truthy value, and does not
    // invalidate `redisplay_generation` on `let`.
    eval.eval_str("(set (make-local-variable 'bidi-inhibit-bpa) nil)")
        .expect("init bidi-inhibit-bpa");
    let fp_bpa_nil = eval.buffer_display_var_fingerprint(buf);
    let gen_before_bpa = eval.redisplay_generation();
    let scope_bpa = eval.specpdl.len();
    eval.specbind_resolved(intern("bidi-inhibit-bpa"), Value::T)
        .expect("let bidi-inhibit-bpa");
    assert_eq!(eval.redisplay_generation(), gen_before_bpa);
    let fp_bpa_t = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(fp_bpa_nil, fp_bpa_t);
    eval.unbind_to(scope_bpa);
    assert_eq!(eval.buffer_display_var_fingerprint(buf), fp_bpa_nil);

    eval.eval_str("(set (make-local-variable 'bidi-inhibit-bpa) (make-hash-table))")
        .expect("truthy hash-table bidi-inhibit-bpa");
    let fp_bpa_ht = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(
        fp_bpa_ht, fp_bpa_t,
        "TruthyOnly bidi-inhibit-bpa must stay Cached and treat all truthy values identically"
    );
}

#[test]
fn f3_window_display_table_fingerprint_catches_aset_and_inner_vector_mutation() {
    use crate::emacs_core::eval::data::window_state::{Frame, Window};
    use neovm_edit::emacs_core::display_metrics::{Rect, WindowId};
    use neovm_value::display_vocab::FrameId;

    let mut eval = new_eval();
    let buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");
    let fid = FrameId(200);
    let wid = WindowId(2001);
    let bounds = Rect::new(0.0, 0.0, 640.0, 480.0);
    let frame = Frame::new(
        fid,
        Value::string("WDT"),
        0,
        640,
        480,
        Window::new_leaf(wid, buf, bounds),
        WindowId(2002),
    );
    eval.frames.frames.insert(fid, frame);
    eval.frames.selected = Some(fid);

    assert_eq!(
        eval.window_display_table_fingerprint(fid, wid),
        DisplayVarFingerprint::Cached(0),
        "nil window display-table must hit fast-path Cached(0)"
    );

    let dt = eval
        .eval_str(
            "(let ((dt (make-char-table 'display-table)))
               (aset dt ?a (vector ?x ?x))
               (setq test-wdt dt)
               dt)",
        )
        .expect("make display-table");
    if let Some(window) = eval
        .frames
        .get_mut(fid)
        .and_then(|f| f.find_window_mut(wid))
        .and_then(|w| w.display_mut())
    {
        window.display_table = dt;
    }
    let fp0 = eval.window_display_table_fingerprint(fid, wid);
    assert_eq!(fp0, eval.window_display_table_fingerprint_by_window(wid));
    assert_ne!(fp0, DisplayVarFingerprint::Cached(0));

    // Direct `aset` on window display-table.
    eval.eval_str("(aset test-wdt ?a (vector ?y))")
        .expect("aset window display-table");
    let fp1 = eval.window_display_table_fingerprint(fid, wid);
    assert_ne!(
        fp0, fp1,
        "aset on window display-table must move fingerprint"
    );

    // In-place `aset` on inner glyph vector (no char-table mutation!).
    eval.eval_str("(aset (aref test-wdt ?a) 0 ?z)")
        .expect("aset inner glyph vector");
    let fp2 = eval.window_display_table_fingerprint(fid, wid);
    assert_ne!(
        fp1, fp2,
        "in-place aset on inner glyph vector of window display-table must move fingerprint"
    );
}

#[test]
fn per_pass_memo_caches_within_pass_and_invalidates_on_write_and_exit() {
    let mut eval = new_eval();
    let buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");

    let guard = eval.enter_display_var_fingerprint_memo();
    let fp0 = eval.buffer_display_var_fingerprint(buf);
    let fp0_hit = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(fp0, fp0_hit);

    // Explicit invalidation refreshes the memoized entry.
    eval.invalidate_display_var_fingerprint_memo();
    let fp0_after_inv = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(fp0, fp0_after_inv);

    // Dropping the guard deactivates and clears the memo.
    drop(guard);

    // Inside a fresh pass, a display-var write or char-table mutation must
    // immediately invalidate the memo.
    eval.eval_str("(setq composition-function-table (make-char-table nil))")
        .expect("init cft");
    let _guard2 = eval.enter_display_var_fingerprint_memo();
    let fp_before_cft = eval.buffer_display_var_fingerprint(buf);
    drop(_guard2);
    eval.eval_str("(set-char-table-range composition-function-table ?a 'rule)")
        .expect("mutate cft");
    let _guard3 = eval.enter_display_var_fingerprint_memo();
    let fp_after_cft = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(fp_before_cft, fp_after_cft);
}

#[test]
fn automatic_composition_cache_invalidates_on_set_char_table_range() {
    let mut eval = new_eval();
    let buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");
    eval.edit.buffers.get_mut(buf).unwrap().insert("ab");
    let table = eval
        .eval_str("(let ((ct (make-char-table nil))) (setq test-cft ct) ct)")
        .expect("make char-table");

    let spans_before = eval
        .edit
        .buffers
        .get(buf)
        .unwrap()
        .automatic_composition_spans(table);
    assert!(spans_before.is_empty());

    // Mutate the table in place without replacing its Value identity.
    eval.eval_str("(set-char-table-range test-cft ?a (list (vector \"ab\" 0 'ignore)))")
        .expect("set-char-table-range");
    let spans_after = eval
        .edit
        .buffers
        .get(buf)
        .unwrap()
        .automatic_composition_spans(table);
    assert_eq!(
        spans_after.len(),
        1,
        "F3: AutomaticCompositionKey must invalidate on set-char-table-range"
    );
}

#[test]
fn n1_per_pass_memo_invalidates_on_lisp_reentry_in_place_mutation() {
    let mut eval = new_eval();
    let buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");

    // Seed face-remapping-alist with a mutable alist cell, plus hooks that
    // mutate the cell in place via `setcdr` (no `setq`, so no named-variable
    // write hook fires — the exact shape of `face-remap-add-relative` inside
    // `window-scroll-functions` / `fontification-functions` / `display (when)`).
    eval.eval_str(
        "(progn
           (setq face-remapping-alist (list (cons 'default '(:foreground \"red\"))))
           (fset 'n1-mutate-funcall
                 (lambda ()
                   (setcdr (car face-remapping-alist) '(:foreground \"green\"))))
           (fset 'n1-mutate-then-error
                 (lambda ()
                   (setcdr (car face-remapping-alist) '(:foreground \"magenta\"))
                   (signal 'error '(\"boom\")))))",
    )
    .expect("setup n1 hooks");

    // Activate one long redisplay pass memo across all three Lisp entry doors.
    eval.enter_display_var_fingerprint_memo_raw();
    let fp_red = eval.buffer_display_var_fingerprint(buf);
    assert!(
        matches!(fp_red, DisplayVarFingerprint::Cached(_)),
        "expected Cached fingerprint for red face-remapping-alist, got {fp_red:?}"
    );
    // Warm memo hit confirms the slot is populated before re-entry.
    assert_eq!(eval.buffer_display_var_fingerprint(buf), fp_red);

    // 1. funcall_general re-entry (e.g. gui_chrome / window-scroll-functions /
    //    fontification-functions).
    eval.funcall_general(Value::symbol("n1-mutate-funcall"), vec![])
        .expect("funcall_general hook");
    let fp_green = eval.buffer_display_var_fingerprint(buf);
    assert!(matches!(fp_green, DisplayVarFingerprint::Cached(_)));
    assert_ne!(
        fp_green, fp_red,
        "N1: funcall_general in-place setcdr inside active pass must invalidate memo"
    );

    // 2. eval_form / eval_sub re-entry (e.g. display (when FORM) / mode-line :eval).
    let form = eval
        .eval_str("'(setcdr (car face-remapping-alist) '(:foreground \"blue\"))")
        .expect("build form");
    eval.eval_form(form).expect("eval_form hook");
    let fp_blue = eval.buffer_display_var_fingerprint(buf);
    assert!(matches!(fp_blue, DisplayVarFingerprint::Cached(_)));
    assert_ne!(
        fp_blue, fp_green,
        "N1: eval_form in-place setcdr inside active pass must invalidate memo"
    );

    // 3. apply1 re-entry with a lambda / closure (e.g. fontification-functions).
    let hook_fn = eval
        .eval_str("(lambda (_pos) (setcdr (car face-remapping-alist) '(:foreground \"yellow\")))")
        .expect("build hook lambda");
    eval.apply1(hook_fn, Value::fixnum(1)).expect("apply1 hook");
    let fp_yellow = eval.buffer_display_var_fingerprint(buf);
    assert!(matches!(fp_yellow, DisplayVarFingerprint::Cached(_)));
    assert_ne!(
        fp_yellow, fp_blue,
        "N1: apply1 in-place setcdr inside active pass must invalidate memo"
    );

    // 4. Nonlocal exit (signaled error) must still invalidate the memo and
    //    unwind `lisp_reentry_depth` cleanly.
    let err = eval.funcall_general(Value::symbol("n1-mutate-then-error"), vec![]);
    assert!(err.is_err(), "expected error signal");
    let fp_magenta = eval.buffer_display_var_fingerprint(buf);
    assert!(matches!(fp_magenta, DisplayVarFingerprint::Cached(_)));
    assert_ne!(
        fp_magenta, fp_yellow,
        "N1: erroring Lisp callback inside active pass must still invalidate memo"
    );

    eval.exit_display_var_fingerprint_memo_raw();
}

#[test]
fn out_of_pass_fingerprint_sees_every_mutation_kind() {
    let mut eval = new_eval();
    let buf = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");

    // 1. Repeated out-of-pass lookups return identical Cached digests.
    let fp0 = eval.buffer_display_var_fingerprint(buf);
    assert!(matches!(fp0, DisplayVarFingerprint::Cached(_)));
    assert_eq!(eval.buffer_display_var_fingerprint(buf), fp0);

    // 2. Out-of-pass in-place `setcdr` and `setcar` on `face-remapping-alist`
    //    (NO `setq`!) must be seen immediately.
    eval.eval_str("(setq face-remapping-alist (list (cons 'default '(:foreground \"red\"))))")
        .expect("seed face-remapping-alist");
    let fp_red = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(eval.buffer_display_var_fingerprint(buf), fp_red);

    eval.eval_str("(setcdr (car face-remapping-alist) '(:foreground \"green\"))")
        .expect("setcdr face-remapping-alist");
    let fp_green = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_green, fp_red,
        "out-of-pass setcdr must change fingerprint"
    );

    eval.eval_str("(setcar (car face-remapping-alist) 'bold)")
        .expect("setcar face-remapping-alist");
    let fp_bold = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_bold, fp_green,
        "out-of-pass setcar must change fingerprint"
    );

    // 3. Out-of-pass `aset` on a string (`wrap-prefix`) and `put-text-property`
    //    on that string must be seen immediately.
    eval.eval_str("(set (make-local-variable 'wrap-prefix) (copy-sequence \"ab\"))")
        .expect("seed wrap-prefix");
    let fp_str0 = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(eval.buffer_display_var_fingerprint(buf), fp_str0);

    eval.eval_str("(aset wrap-prefix 0 ?z)")
        .expect("aset wrap-prefix byte");
    let fp_str1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_str1, fp_str0,
        "out-of-pass string aset must change fingerprint"
    );

    eval.eval_str("(put-text-property 0 1 'face 'bold wrap-prefix)")
        .expect("put-text-property on wrap-prefix");
    let fp_str2 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_str2, fp_str1,
        "out-of-pass put-text-property on string must change fingerprint"
    );

    // 4. Out-of-pass `aset` on `buffer-display-table` AND on an inner glyph
    //    vector inside `buffer-display-table` must be seen immediately.
    eval.eval_str(
        "(progn
           (setq buffer-display-table (make-char-table 'display-table))
           (aset buffer-display-table ?a (vector ?x)))",
    )
    .expect("seed buffer-display-table");
    let fp_dt0 = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(eval.buffer_display_var_fingerprint(buf), fp_dt0);

    eval.eval_str("(aset (aref buffer-display-table ?a) 0 ?y)")
        .expect("aset inner glyph vector");
    let fp_dt1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_dt1, fp_dt0,
        "out-of-pass aset on inner glyph vector must change fingerprint"
    );

    // 5. Out-of-pass `set-char-table-range` on `composition-function-table`
    //    and `glyphless-char-display` must advance `char_table_revision`.
    eval.eval_str("(setq composition-function-table (make-char-table nil))")
        .expect("seed cft");
    let fp_cft0 = eval.buffer_display_var_fingerprint(buf);
    eval.eval_str("(set-char-table-range composition-function-table ?a 'rule)")
        .expect("mutate cft");
    let fp_cft1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_cft1, fp_cft0,
        "out-of-pass set-char-table-range must change fingerprint"
    );
    eval.eval_str("(setq glyphless-char-display (make-char-table 'glyphless-char-display))")
        .expect("seed glyphless-char-display");
    let fp_gcd0 = eval.buffer_display_var_fingerprint(buf);
    eval.eval_str("(set-char-table-range glyphless-char-display ?\\x00 'hex-code)")
        .expect("mutate glyphless-char-display");
    let fp_gcd1 = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_gcd1, fp_gcd0,
        "out-of-pass set-char-table-range on glyphless-char-display must change fingerprint"
    );

    // 6. Out-of-pass `kill-all-local-variables` resets local display vars.
    eval.eval_str("(set (make-local-variable 'truncate-lines) t)")
        .expect("set local truncate-lines");
    let fp_local = eval.buffer_display_var_fingerprint(buf);
    assert_eq!(eval.buffer_display_var_fingerprint(buf), fp_local);
    eval.eval_str("(kill-all-local-variables)")
        .expect("kill-all-local-variables");
    let fp_killed = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_killed, fp_local,
        "out-of-pass kill-all-local-variables must change fingerprint"
    );

    // 7. Out-of-pass `defvaralias` targeting a plain display var (and
    //    subsequent `makunbound` on that alias), plus writing through an alias
    //    to a forwarded display var, must be seen immediately.
    eval.eval_str("(setq alias-src 7)").expect("seed alias-src");
    let fp_before_alias = eval.buffer_display_var_fingerprint(buf);
    eval.eval_str("(defvaralias 'header-line-indent-width 'alias-src)")
        .expect("defvaralias header-line-indent-width");
    let fp_after_alias = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_after_alias, fp_before_alias,
        "out-of-pass defvaralias must change fingerprint"
    );
    eval.eval_str("(makunbound 'header-line-indent-width)")
        .expect("makunbound header-line-indent-width alias");
    let fp_after_makunbound = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_after_makunbound, fp_after_alias,
        "out-of-pass makunbound of display-var alias must change fingerprint"
    );
    eval.eval_str("(defvaralias 'my-tab-alias 'tab-width)")
        .expect("defvaralias my-tab-alias");
    let fp_before_tab_alias_set = eval.buffer_display_var_fingerprint(buf);
    eval.eval_str("(setq my-tab-alias 4)")
        .expect("setq through alias");
    let fp_after_tab_alias_set = eval.buffer_display_var_fingerprint(buf);
    assert_ne!(
        fp_after_tab_alias_set, fp_before_tab_alias_set,
        "out-of-pass setq through alias to display var must change fingerprint"
    );
}

#[test]
fn f2_buffer_swap_text_invalidates_display_var_fingerprint_and_body_redisplay() {
    let mut eval = new_eval();
    let buf_a = eval.edit.buffers.create_buffer("*f2-swap-a*");
    let buf_b = eval.edit.buffers.create_buffer("*f2-swap-b*");
    eval.edit.buffers.set_current(buf_a);
    eval.eval_str("(setq bidi-paragraph-direction 'right-to-left)")
        .expect("set bidi-paragraph-direction in a");
    eval.edit.buffers.set_current(buf_b);
    eval.eval_str("(setq bidi-paragraph-direction nil)")
        .expect("set bidi-paragraph-direction in b");
    eval.edit.buffers.set_current(buf_a);

    let wid = WindowId(1);
    let rev_a_before = eval.body_redisplay_revision(wid, buf_a);
    let rev_b_before = eval.body_redisplay_revision(wid, buf_b);

    // Prime the active pass memo before calling `buffer-swap-text` directly
    // (through the builtin, without going through `eval_str` so Lisp re-entry
    // does not mask a missing Rust-side invalidation).
    eval.enter_display_var_fingerprint_memo_raw();
    let fp_a_before = eval.buffer_display_var_fingerprint(buf_a);
    let fp_b_before = eval.buffer_display_var_fingerprint(buf_b);
    assert_ne!(
        fp_a_before, fp_b_before,
        "buffers with distinct bidi-paragraph-direction must have distinct fingerprints"
    );

    let swap_result = neovm_edit::emacs_core::buffer::builtin_buffer_swap_text(
        &mut eval,
        vec![Value::make_buffer(buf_b)],
    );
    assert!(swap_result.is_ok(), "buffer-swap-text must succeed");

    let fp_a_after = eval.buffer_display_var_fingerprint(buf_a);
    let fp_b_after = eval.buffer_display_var_fingerprint(buf_b);
    eval.exit_display_var_fingerprint_memo_raw();
    assert_ne!(
        fp_a_after, fp_a_before,
        "F2: buffer-swap-text must invalidate buf_a display-var fingerprint"
    );
    assert_ne!(
        fp_b_after, fp_b_before,
        "F2: buffer-swap-text must invalidate buf_b display-var fingerprint"
    );
    assert_eq!(
        fp_a_after, fp_b_before,
        "F2: buf_a must observe buf_b's swapped bidi display-var slots"
    );
    assert_eq!(
        fp_b_after, fp_a_before,
        "F2: buf_b must observe buf_a's swapped bidi display-var slots"
    );
    assert_ne!(
        eval.body_redisplay_revision(wid, buf_a),
        rev_a_before,
        "F2: buffer-swap-text must advance buf_a body_redisplay_revision"
    );
    assert_ne!(
        eval.body_redisplay_revision(wid, buf_b),
        rev_b_before,
        "F2: buffer-swap-text must advance buf_b body_redisplay_revision"
    );
}
