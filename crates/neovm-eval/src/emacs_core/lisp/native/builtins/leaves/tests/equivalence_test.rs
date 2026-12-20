//! Leaf equivalence harness (design `p1-2-builtin-intrinsics` §6.4): every
//! leaf against its reference on a shared argument pool.
//!
//! * A Bcall leaf's reference is the REGISTERED builtin, called through its
//!   function pointer (the body `funcall_subr` runs).
//! * An opcode leaf's reference is the interpreter's opcode arm, run as
//!   `(lambda (a [b]) (OP a [b]))` on the VM.
//!
//! Every successful answer must be the reference's own bits (every leaf here
//! answers an existing object or an immediate); every signal the same
//! condition with the same data; `Generic` exactly on the declared bounce
//! shapes, each of which the pool exercises. Both settings of
//! `symbols-with-pos-enabled` are run. The pool is built by ONE evaluation
//! and rooted, so a collection between cases cannot free half of it.

use super::*;
use crate::emacs_core::bytecode::opcode::Op;
use crate::emacs_core::bytecode::{ByteCodeFunction, Vm};
use crate::emacs_core::eval::subr_abi::SubrFn;
use crate::emacs_core::print::print_value;
use crate::emacs_core::subr::leaf::LEAVES;
use neovm_value::error::Flow;
use neovm_value::value::LambdaParams;

/// The general pool: every shape a list, sequence, symbol or string builtin
/// distinguishes, including improper and circular lists, symbols with
/// positions, and each string storage kind.
const POOL: &[&str] = &[
    "0",
    "1",
    "2",
    "-1",
    "127",
    "128",
    "most-positive-fixnum",
    "(expt 2 70)",
    "(- (expt 2 70))",
    "1.5",
    "-0.0",
    "nil",
    "t",
    "'a",
    "'b",
    "'leaf-sym",
    ":kw",
    "(position-symbol 'a 7)",
    "\"abc\"",
    "\"ABC\"",
    "\"\"",
    "(string-to-multibyte \"abc\")",
    "\"a\u{3b2}c\"",
    "(string-to-unibyte \"a\\377c\")",
    "'(a b c)",
    "'(1 2 3)",
    "'((a . 1) (b . 2) (\"s\" . 3))",
    "'(a . b)",
    "'(a b . c)",
    "(let ((l (list 1 2 3))) (setcdr (cdr (cdr l)) l) l)",
    "(make-list 200 'x)",
    "[1 2 3]",
    "(record 'foo 1)",
    "(make-bool-vector 3 t)",
    "(make-char-table 'foo)",
    "(make-hash-table)",
    "(symbol-function 'car)",
];

fn params(n: usize) -> LambdaParams {
    LambdaParams {
        // SAFETY: test placeholder id, never resolved (peer seal N8).
        required: (1..=n as u32)
            .map(|id| unsafe { SymId::from_raw(id) })
            .collect(),
        optional: Vec::new(),
        rest: None,
    }
}

/// `(lambda (a [b]) (OP a [b]))`.
fn opcode_fn(op: Op, nargs: usize) -> ByteCodeFunction {
    let mut f = ByteCodeFunction::new(params(nargs));
    f.set_lexical(true);
    f.set_ops(match nargs {
        1 => vec![Op::StackRef(0), op, Op::Return],
        _ => vec![Op::StackRef(1), Op::StackRef(1), op, Op::Return],
    });
    f.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(8));
    f
}

/// The opcode an opcode leaf stands in for.
fn leaf_opcode(id: LeafId) -> Option<Op> {
    Some(match id {
        LeafId::Get => Op::Get,
        LeafId::Length => Op::Length,
        LeafId::Nth => Op::Nth,
        LeafId::Nthcdr => Op::Nthcdr,
        LeafId::Elt => Op::Elt,
        LeafId::Memq => Op::Memq,
        LeafId::Assq => Op::Assq,
        LeafId::Member => Op::Member,
        LeafId::Equal => Op::Equal,
        LeafId::StringEqual => Op::StringEqual,
        LeafId::StringLessp => Op::StringLessp,
        LeafId::SymbolValue => Op::SymbolValue,
        LeafId::Gethash
        | LeafId::Puthash
        | LeafId::Remhash
        | LeafId::HashTableCount
        | LeafId::HashTableP
        | LeafId::HashTableTest
        | LeafId::HashTableSize
        | LeafId::HashTableWeakness
        | LeafId::SxhashEq
        | LeafId::SxhashEql
        | LeafId::SxhashEqual
        | LeafId::SxhashEqualIncludingProperties
        | LeafId::PlistGet
        | LeafId::GetCharProperty
        | LeafId::BufferLocalValue
        | LeafId::Assoc
        | LeafId::Rassq
        | LeafId::Delq
        | LeafId::CopySequence
        | LeafId::SymbolName
        | LeafId::Boundp
        | LeafId::Keywordp => return None,
    })
}

/// A reference's or a leaf's outcome, comparable across the two.
#[derive(Debug)]
enum Outcome {
    Value(Value),
    Signal(SymId, Vec<Value>),
    Generic,
}

fn outcome_of_flow(flow: Flow) -> Outcome {
    match flow.as_signal() {
        Some(sig) => Outcome::Signal(sig.symbol, sig.data.clone()),
        None => panic!("a leaf reference exited with {flow:?}"),
    }
}

fn run_leaf(ctx: &Context, spec: &'static LeafSpec, args: &[Value]) -> Outcome {
    match crate::emacs_core::subr::leaf::call_checked(spec, ctx, args) {
        Ok(v) => Outcome::Value(v),
        Err(LeafExit::Signal(flow)) => outcome_of_flow(flow),
        Err(LeafExit::Generic) => Outcome::Generic,
    }
}

fn run_reference(ctx: &mut Context, spec: &LeafSpec, args: &[Value]) -> Outcome {
    let result = match spec.shape {
        LeafShape::Bcall => {
            let entry = crate::emacs_core::eval::lookup_global_subr_entry(intern(spec.name))
                .expect("registered");
            let arg = |i: usize| args.get(i).copied().unwrap_or(Value::NIL);
            match entry.function.expect("a function") {
                SubrFn::A1(f) => f(ctx, arg(0)),
                SubrFn::A2(f) => f(ctx, arg(0), arg(1)),
                SubrFn::A3(f) => f(ctx, arg(0), arg(1), arg(2)),
                _ => panic!("{}: not a fixed-arity builtin", spec.name),
            }
        }
        LeafShape::Opcode => {
            let op = leaf_opcode(spec.id).expect("an opcode leaf has an opcode");
            let f = opcode_fn(op, spec.entry.slots() as usize);
            Vm::from_context(ctx).execute(&f, args.to_vec())
        }
    };
    match result {
        Ok(v) => Outcome::Value(v),
        Err(flow) => outcome_of_flow(flow),
    }
}

fn same_value(a: Value, b: Value) -> bool {
    a.bits() == b.bits()
        || (a.is_string()
            && b.is_string()
            && neovm_value::value::try_equal_value_swp(&a, &b, 0, false).unwrap_or(false))
}

fn describe(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Value(v) if v.is_cons() => format!("value #x{:x}", v.bits()),
        Outcome::Value(v) => format!("value {}", print_value(v)),
        Outcome::Signal(sym, data) => format!(
            "signal {} ({} data)",
            neovm_value::intern::resolve_sym(*sym),
            data.len()
        ),
        Outcome::Generic => "generic".to_string(),
    }
}

/// Run one case; `bounce` says whether its arguments are a declared bounce
/// shape. Returns whether the leaf bounced.
fn check(
    ctx: &mut Context,
    spec: &'static LeafSpec,
    args: &[Value],
    bounce: bool,
    what: &str,
) -> bool {
    let got = run_leaf(ctx, spec, args);
    check_leaf_outcome(ctx, spec, args, bounce, what, got)
}

fn check_leaf_outcome(
    ctx: &mut Context,
    spec: &'static LeafSpec,
    args: &[Value],
    bounce: bool,
    what: &str,
    got: Outcome,
) -> bool {
    if let Outcome::Generic = got {
        assert!(
            bounce,
            "{what}: the leaf bounced a shape it does not declare"
        );
        return true;
    }
    assert!(
        !bounce,
        "{what}: a declared bounce shape was answered: {}",
        describe(&got)
    );
    let want = run_reference(ctx, spec, args);
    // An allocating leaf answers a fresh object: compare those by `equal`.
    let fresh = spec.effects.contains(Effects::ALLOCATES);
    let agree = match (&got, &want) {
        (Outcome::Value(a), Outcome::Value(b)) if fresh => {
            same_value(*a, *b)
                || neovm_value::value::try_equal_value_swp(a, b, 0, false).unwrap_or(false)
        }
        (Outcome::Value(a), Outcome::Value(b)) => same_value(*a, *b),
        (Outcome::Signal(sa, da), Outcome::Signal(sb, db)) => {
            sa == sb && da.len() == db.len() && da.iter().zip(db).all(|(a, b)| same_value(*a, *b))
        }
        _ => false,
    };
    assert!(
        agree,
        "{what}: leaf {} vs reference {}",
        describe(&got),
        describe(&want)
    );
    false
}

/// Evaluate `(list SRC...)` once and root the result.
fn pool(ctx: &mut Context, sources: &[&str]) -> Vec<Value> {
    let list = ctx
        .eval_str(&format!("(list {})", sources.join(" ")))
        .expect("pool evaluates");
    crate::emacs_core::eval::push_scratch_gc_root(list);
    neovm_value::value::list_to_vec(&list).expect("a proper list")
}

fn setup(ctx: &mut Context) {
    ctx.eval_str(
        "(progn (put 'leaf-sym 'p 'v) (put 'leaf-sym 'q nil) (put 'a 'p 'a-p)
                (define-hash-table-test 'leaf-ci
                  #'(lambda (x y) (equal x y)) #'(lambda (k) (sxhash-equal k))))",
    )
    .expect("setup");
}

fn set_swp(ctx: &mut Context, on: bool) {
    ctx.symbols_with_pos_enabled = on;
}

/// Every opcode leaf over the whole pool (pairs for two-slot leaves).
#[test]
fn opcode_leaves_match_their_opcode_arm() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    setup(&mut ctx);
    let values = pool(&mut ctx, POOL);
    let mut checked = 0usize;
    for on in [false, true] {
        set_swp(&mut ctx, on);
        for &spec in LEAVES.iter().filter(|s| s.shape == LeafShape::Opcode) {
            match spec.entry.slots() {
                1 => {
                    for (i, &a) in values.iter().enumerate() {
                        let what = format!("({} {}) swp={on}", spec.name, POOL[i]);
                        check(&mut ctx, spec, &[a], false, &what);
                        checked += 1;
                    }
                }
                _ => {
                    for (i, &a) in values.iter().enumerate() {
                        for (j, &b) in values.iter().enumerate() {
                            let what = format!("({} {} {}) swp={on}", spec.name, POOL[i], POOL[j]);
                            check(&mut ctx, spec, &[a, b], false, &what);
                            checked += 1;
                        }
                    }
                }
            }
        }
    }
    set_swp(&mut ctx, false);
    assert!(checked > 10_000, "the matrix ran ({checked} cases)");
}

/// `gethash` over key × table × default, including a user-test table (the
/// declared bounce) and non-tables (the signal).
#[test]
fn gethash_leaf_matches_the_builtin() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    setup(&mut ctx);
    let tables = pool(
        &mut ctx,
        &[
            "(let ((h (make-hash-table :test 'eq))) (puthash 7 'seven h) (puthash 'a 1 h) h)",
            "(let ((h (make-hash-table :test 'eql))) (puthash 1.5 'f h) (puthash (expt 2 70) 'big h) h)",
            "(let ((h (make-hash-table :test 'equal))) (puthash \"s\" 3 h) (puthash '(1 2) 'l h) h)",
            "(let ((h (make-hash-table :test 'leaf-ci))) (puthash \"s\" 4 h) h)",
            "(make-hash-table)",
            "nil",
            "5",
            "'(a . 1)",
        ],
    );
    let keys = pool(
        &mut ctx,
        &[
            "7",
            "'a",
            "\"s\"",
            "(copy-sequence \"s\")",
            "1.5",
            "(expt 2 70)",
            "'(1 2)",
            "nil",
            "(position-symbol 'a 3)",
        ],
    );
    let defaults = pool(&mut ctx, &["nil", "'dflt"]);
    let mut bounced = 0;
    for on in [false, true] {
        set_swp(&mut ctx, on);
        for (ti, &table) in tables.iter().enumerate() {
            let user = ti == 3;
            for &key in &keys {
                for &default in &defaults {
                    let what = format!("(gethash key table#{ti} ..) swp={on}");
                    if check(&mut ctx, &GETHASH, &[key, table, default], user, &what) {
                        bounced += 1;
                    }
                }
                // The two-argument call: DEFAULT arrives as nil.
                let what = format!("(gethash key table#{ti}) swp={on}");
                if check(&mut ctx, &GETHASH, &[key, table], user, &what) {
                    bounced += 1;
                }
            }
        }
    }
    set_swp(&mut ctx, false);
    assert!(bounced > 0, "the user-test bounce shape was exercised");
}

/// `plist-get` over plist × prop × predicate: a non-nil PREDICATE bounces.
#[test]
fn plist_get_leaf_matches_the_builtin() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    setup(&mut ctx);
    let plists = pool(
        &mut ctx,
        &[
            "'(a 1 b 2 c 3)",
            "'(a 1 . b)",
            "'(a)",
            "'(1 x \"s\" y)",
            "nil",
            "5",
            "(let ((l (list 'a 1 'b 2))) (setcdr (cdr (cdr (cdr l))) l) l)",
        ],
    );
    let props = pool(
        &mut ctx,
        &[
            "'a",
            "'b",
            "'c",
            "'z",
            "1",
            "\"s\"",
            "(position-symbol 'b 2)",
        ],
    );
    let predicates = pool(&mut ctx, &["nil", "#'equal"]);
    let mut bounced = 0;
    for on in [false, true] {
        set_swp(&mut ctx, on);
        for (pi, &plist) in plists.iter().enumerate() {
            for &prop in &props {
                for (qi, &predicate) in predicates.iter().enumerate() {
                    let what = format!("(plist-get plist#{pi} prop pred#{qi}) swp={on}");
                    if check(
                        &mut ctx,
                        &PLIST_GET,
                        &[plist, prop, predicate],
                        qi == 1,
                        &what,
                    ) {
                        bounced += 1;
                    }
                }
            }
        }
    }
    set_swp(&mut ctx, false);
    assert!(bounced > 0, "the predicate bounce shape was exercised");
}

/// `get-char-property` over positions × props × objects: text properties,
/// an overlay, a string object, another buffer, and every position error.
#[test]
fn get_char_property_leaf_matches_the_builtin() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.eval_str(
        "(progn
           (set-buffer (get-buffer-create \" leaf-gcp\"))
           (insert \"hello world\")
           (put-text-property 3 5 'p 'text)
           (overlay-put (make-overlay 4 7) 'p 'overlay)
           (overlay-put (make-overlay 8 9) 'q 'only-q)
           (save-current-buffer
             (set-buffer (get-buffer-create \" leaf-gcp-other\"))
             (insert \"xyz\") (put-text-property 1 2 'p 'other)))",
    )
    .expect("buffer setup");
    let positions = pool(
        &mut ctx,
        &[
            "1",
            "3",
            "4",
            "5",
            "8",
            "11",
            "12",
            "0",
            "100",
            "-1",
            "'x",
            "(point-marker)",
            "1.0",
        ],
    );
    let props = pool(&mut ctx, &["'p", "'q", "'r", "nil", "5"]);
    let objects = pool(
        &mut ctx,
        &[
            "nil",
            "(current-buffer)",
            "(get-buffer-create \" leaf-gcp-other\")",
            "(let ((s (copy-sequence \"abcd\"))) (put-text-property 1 3 'p 'str s) s)",
            "5",
        ],
    );
    for (xi, &pos) in positions.iter().enumerate() {
        for (pi, &prop) in props.iter().enumerate() {
            for (oi, &object) in objects.iter().enumerate() {
                let what = format!("(get-char-property pos#{xi} prop#{pi} obj#{oi})");
                check(
                    &mut ctx,
                    &GET_CHAR_PROPERTY,
                    &[pos, prop, object],
                    false,
                    &what,
                );
            }
            let what = format!("(get-char-property pos#{xi} prop#{pi})");
            check(&mut ctx, &GET_CHAR_PROPERTY, &[pos, prop], false, &what);
        }
    }
}

/// Variables of every shape the read tiers distinguish: plain (bound, nil,
/// void), buffer-local (`make-variable-buffer-local`; `make-local-variable` in one buffer),
/// an alias, per-buffer forwarded slots (local and not), forwarders that
/// hold their own value (int, bool, object, per-keyboard), the dedicated
/// `buffer-undo-list`, nil, t, a keyword, a symbol with position, and
/// non-symbols.
const VARIABLES: &[&str] = &[
    "'leaf-plain",
    "'leaf-nil",
    "'leaf-void",
    "'leaf-local",
    "'leaf-lset",
    "'leaf-alias",
    "'fill-column",
    "'case-fold-search",
    "'tab-width",
    "'gc-cons-threshold",
    "'debug-on-error",
    "'load-path",
    "'last-command",
    "'prefix-arg",
    "'buffer-undo-list",
    "'buffer-file-name",
    "nil",
    "t",
    ":kw",
    "(position-symbol 'leaf-plain 3)",
    "5",
    "\"leaf-plain\"",
];

/// Define [`VARIABLES`] and two buffers, `a` with its own bindings of the
/// buffer-local ones (loaded into their caches, so the cached tiers hit) and
/// `b` without.
fn variable_setup(ctx: &mut Context) {
    ctx.eval_str(
        "(progn
           (defvar leaf-plain 'plain)
           (defvar leaf-nil nil)
           (defvar leaf-local 'local-default)
           (make-variable-buffer-local 'leaf-local)
           (defvar leaf-lset 'lset-global)
           (defvaralias 'leaf-alias 'leaf-plain)
           (get-buffer-create \" leaf-vars-b\")
           (set-buffer (get-buffer-create \" leaf-vars-a\"))
           (setq leaf-local 'a-local)
           (set (make-local-variable 'leaf-lset) 'a-lset)
           (setq fill-column 33)
           (setq buffer-undo-list t)
           (setq leaf-local leaf-local leaf-lset leaf-lset))",
    )
    .expect("variable setup");
}

/// `symbol-value` over every variable shape, current buffer `a` (whose
/// buffer-local bindings are loaded) and `b`, against `Op::SymbolValue`.
#[test]
fn symbol_value_leaf_matches_its_opcode_arm_on_every_variable_shape() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::eval::{VarCacheEvent, var_cache_event_count};
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    variable_setup(&mut ctx);
    let variables = pool(&mut ctx, VARIABLES);
    let hits = || {
        var_cache_event_count(VarCacheEvent::ReadLocalized)
            + var_cache_event_count(VarCacheEvent::ReadBufferSlot)
            + var_cache_event_count(VarCacheEvent::ReadForwarded)
    };
    let mut checked = 0;
    for buffer in [" leaf-vars-a", " leaf-vars-b"] {
        ctx.eval_str(&format!("(set-buffer {buffer:?})"))
            .expect("set-buffer");
        for on in [false, true] {
            set_swp(&mut ctx, on);
            for (i, &v) in variables.iter().enumerate() {
                let what = format!("(symbol-value {}) in {buffer:?} swp={on}", VARIABLES[i]);
                // Only the leaf must leave the cached-tier census unchanged.
                // The VM reference's signal dispatch visibly reads forwarded
                // hook/debug variables, so it runs outside this interval.
                let hits0 = hits();
                let got = run_leaf(&ctx, &SYMBOL_VALUE, &[v]);
                assert_eq!(hits(), hits0, "{what}: the leaf reached a cached tier");
                check_leaf_outcome(&mut ctx, &SYMBOL_VALUE, &[v], false, &what, got);
                checked += 1;
            }
        }
    }
    set_swp(&mut ctx, false);
    assert_eq!(checked, 88, "every variable shape, buffer and symbol mode");
}

/// The first leaf batch's read-only and allocating leaves over the pool
/// (pairs for `rassq`), with `symbols-with-pos-enabled` off and on, against
/// the registered builtins.
#[test]
fn batch_leaves_match_their_builtins() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    setup(&mut ctx);
    let values = pool(&mut ctx, POOL);
    let alists = pool(
        &mut ctx,
        &[
            "'((a . 1) (b . 2) (\"s\" . 3) (1 . a) (nil . t))",
            "'((1 . 2) x (3 . 1))",
            "'((a . 1) . b)",
            "(let ((l (list (cons 1 2) (cons 3 4)))) (setcdr (cdr l) l) l)",
        ],
    );
    let mut checked = 0usize;
    for on in [false, true] {
        set_swp(&mut ctx, on);
        for spec in [&COPY_SEQUENCE, &SYMBOL_NAME, &BOUNDP, &KEYWORDP] {
            for (i, &a) in values.iter().enumerate() {
                let what = format!("({} {}) swp={on}", spec.name, POOL[i]);
                check(&mut ctx, spec, &[a], false, &what);
                checked += 1;
            }
        }
        for (i, &key) in values.iter().enumerate() {
            for (j, &list) in values.iter().chain(&alists).enumerate() {
                let what = format!("(rassq {} list#{j}) swp={on}", POOL[i]);
                check(&mut ctx, &RASSQ, &[key, list], false, &what);
                checked += 1;
            }
        }
    }
    set_swp(&mut ctx, false);
    assert!(checked > 2_000, "{checked}");
}

/// `assoc` over key x alist x TESTFN: a TESTFN bounces (the builtin calls
/// it through funcall).
#[test]
fn assoc_leaf_matches_the_builtin() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    setup(&mut ctx);
    let keys = pool(
        &mut ctx,
        &[
            "'a",
            "'z",
            "\"s\"",
            "1",
            "(expt 2 70)",
            "1.5",
            "nil",
            "(position-symbol 'a 4)",
        ],
    );
    let alists = pool(
        &mut ctx,
        &[
            "'((a . 1) (b . 2) (\"s\" . 3) (1 . a) (nil . t) (1.5 . f))",
            "(list (cons (expt 2 70) 'big))",
            "'(x (a . 1))",
            "'((a . 1) . b)",
            "nil",
            "5",
            "(let ((l (list (cons 'q 1) (cons 'r 2)))) (setcdr (cdr l) l) l)",
        ],
    );
    let testfns = pool(&mut ctx, &["nil", "#'eq"]);
    let mut bounced = 0;
    for on in [false, true] {
        set_swp(&mut ctx, on);
        for (ki, &key) in keys.iter().enumerate() {
            for (ai, &alist) in alists.iter().enumerate() {
                for (ti, &testfn) in testfns.iter().enumerate() {
                    let what = format!("(assoc key#{ki} alist#{ai} fn#{ti}) swp={on}");
                    if check(&mut ctx, &ASSOC, &[key, alist, testfn], ti == 1, &what) {
                        bounced += 1;
                    }
                }
                let what = format!("(assoc key#{ki} alist#{ai}) swp={on}");
                check(&mut ctx, &ASSOC, &[key, alist], false, &what);
            }
        }
    }
    set_swp(&mut ctx, false);
    assert!(bounced > 0);
}

/// `puthash`, `remhash`, and `hash-table-count` Bcall leaves match their
/// builtins across standard tests, user-test bounces, and non-table signals.
#[test]
fn puthash_remhash_and_hash_table_count_leaves_match_builtins() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    setup(&mut ctx);

    // 1. hash-table-count (pure read leaf)
    let tables = pool(
        &mut ctx,
        &[
            "(make-hash-table :test 'eq)",
            "(let ((h (make-hash-table :test 'equal))) (puthash \"a\" 1 h) (puthash \"b\" 2 h) h)",
            "(let ((h (make-hash-table :test 'leaf-ci))) (puthash \"x\" 9 h) h)",
            "nil",
            "5",
        ],
    );
    for (ti, &table) in tables.iter().enumerate() {
        let what = format!("(hash-table-count table#{ti})");
        check(&mut ctx, &HASH_TABLE_COUNT, &[table], false, &what);
        check(
            &mut ctx,
            &HASH_TABLE_P,
            &[table],
            false,
            &format!("(hash-table-p table#{ti})"),
        );
        check(
            &mut ctx,
            &HASH_TABLE_TEST,
            &[table],
            false,
            &format!("(hash-table-test table#{ti})"),
        );
        check(
            &mut ctx,
            &HASH_TABLE_SIZE,
            &[table],
            false,
            &format!("(hash-table-size table#{ti})"),
        );
        check(
            &mut ctx,
            &HASH_TABLE_WEAKNESS,
            &[table],
            false,
            &format!("(hash-table-weakness table#{ti})"),
        );
    }

    // 1b. sxhash-* pure 1-arg leaves
    let sxhash_inputs = pool(
        &mut ctx,
        &[
            "nil",
            "t",
            "0",
            "-42",
            "3.5",
            "'sym",
            "\"hello\"",
            "'(1 \"a\" [x y])",
            "(make-hash-table :test 'eq :weakness 'key)",
        ],
    );
    for (ii, &item) in sxhash_inputs.iter().enumerate() {
        for (leaf, name) in [
            (&SXHASH_EQ, "sxhash-eq"),
            (&SXHASH_EQL, "sxhash-eql"),
            (&SXHASH_EQUAL, "sxhash-equal"),
            (
                &SXHASH_EQUAL_INCLUDING_PROPERTIES,
                "sxhash-equal-including-properties",
            ),
        ] {
            check(
                &mut ctx,
                leaf,
                &[item],
                false,
                &format!("({name} item#{ii})"),
            );
        }
    }

    // 2. puthash & remhash (mutating leaves: run each on a fresh twin table)
    let table_exprs = [
        (
            "(let ((h (make-hash-table :test 'eq))) (puthash 'a 1 h) h)",
            false,
        ),
        (
            "(let ((h (make-hash-table :test 'equal))) (puthash \"s\" 3 h) h)",
            false,
        ),
        (
            "(let ((h (make-hash-table :test 'leaf-ci))) (puthash \"s\" 4 h) h)",
            true,
        ),
        ("5", false),
    ];
    let key_exprs = ["'a", "'z", "\"s\"", "7"];
    let mut put_bounced = 0usize;
    let mut rem_bounced = 0usize;

    for (table_src, expect_bounce) in table_exprs {
        for key_src in key_exprs {
            let make_pair = |ctx: &mut Context| {
                let pair = ctx
                    .eval_str(&format!("(list {key_src} {table_src})"))
                    .expect("case");
                crate::emacs_core::eval::push_scratch_gc_root(pair);
                (pair.cons_car(), pair.cons_cdr().cons_car())
            };

            let (k1, t1) = make_pair(&mut ctx);
            let got_put = run_leaf(&ctx, &PUTHASH, &[k1, Value::fixnum(99), t1]);
            if expect_bounce {
                assert!(
                    matches!(got_put, Outcome::Generic),
                    "(puthash {key_src} 99 {table_src}) must bounce"
                );
                put_bounced += 1;
            } else {
                let (k2, t2) = make_pair(&mut ctx);
                let want_put = run_reference(&mut ctx, &PUTHASH, &[k2, Value::fixnum(99), t2]);
                match (&got_put, &want_put) {
                    (Outcome::Value(a), Outcome::Value(b)) => {
                        assert_eq!(print_value(a), print_value(b));
                        assert_eq!(
                            t1.as_hash_table().unwrap().data.len(),
                            t2.as_hash_table().unwrap().data.len()
                        );
                    }
                    (Outcome::Signal(sa, _), Outcome::Signal(sb, _)) => assert_eq!(sa, sb),
                    _ => panic!(
                        "puthash mismatch: {} vs {}",
                        describe(&got_put),
                        describe(&want_put)
                    ),
                }
            }

            let (rk1, rt1) = make_pair(&mut ctx);
            let got_rem = run_leaf(&ctx, &REMHASH, &[rk1, rt1]);
            if expect_bounce {
                assert!(
                    matches!(got_rem, Outcome::Generic),
                    "(remhash {key_src} {table_src}) must bounce"
                );
                rem_bounced += 1;
            } else {
                let (rk2, rt2) = make_pair(&mut ctx);
                let want_rem = run_reference(&mut ctx, &REMHASH, &[rk2, rt2]);
                match (&got_rem, &want_rem) {
                    (Outcome::Value(a), Outcome::Value(b)) => {
                        assert_eq!(print_value(a), print_value(b));
                        assert_eq!(
                            rt1.as_hash_table().unwrap().data.len(),
                            rt2.as_hash_table().unwrap().data.len()
                        );
                    }
                    (Outcome::Signal(sa, _), Outcome::Signal(sb, _)) => assert_eq!(sa, sb),
                    _ => panic!(
                        "remhash mismatch: {} vs {}",
                        describe(&got_rem),
                        describe(&want_rem)
                    ),
                }
            }
        }
    }
    assert!(put_bounced > 0 && rem_bounced > 0);
}

/// `delq` unlinks in place, so each case runs on its own fresh copy of the
/// list for the leaf and for the builtin: the answers and the lists left
/// behind must print the same.
#[test]
fn delq_leaf_matches_the_builtin() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let lists = [
        "(list 'a 'b 'a 'c 'a)",
        "(list 'a)",
        "(list 1 2 1)",
        "(list 'a 'b)",
        "(cons 'a (cons 'b 'c))",
        "(cons 'a 'a)",
        "nil",
        "5",
    ];
    let elts = ["'a", "'b", "1", "'z", "nil"];
    // A proper list prints; anything else is compared by its shape only.
    let show = |v: Value| {
        if !v.is_cons() || neovm_value::value::list_to_vec(&v).is_some() {
            print_value(&v)
        } else {
            "#<improper or circular>".to_string()
        }
    };
    for elt in elts {
        for list in lists {
            let make = |ctx: &mut Context| {
                let pair = ctx.eval_str(&format!("(list {elt} {list})")).expect("case");
                crate::emacs_core::eval::push_scratch_gc_root(pair);
                (pair.cons_car(), pair.cons_cdr().cons_car())
            };
            let (e1, l1) = make(&mut ctx);
            let got = run_leaf(&ctx, &DELQ, &[e1, l1]);
            let (e2, l2) = make(&mut ctx);
            let want = run_reference(&mut ctx, &DELQ, &[e2, l2]);
            let what = format!("(delq {elt} {list})");
            match (&got, &want) {
                (Outcome::Value(a), Outcome::Value(b)) => {
                    assert_eq!(show(*a), show(*b), "{what}");
                    assert_eq!(show(l1), show(l2), "{what}: the list left behind");
                }
                (Outcome::Signal(sa, da), Outcome::Signal(sb, db)) => {
                    assert_eq!(sa, sb, "{what}");
                    assert_eq!(da.len(), db.len(), "{what}");
                }
                _ => panic!(
                    "{what}: leaf {} vs builtin {}",
                    describe(&got),
                    describe(&want)
                ),
            }
        }
    }
}

/// Every declared bounce shape is one the harness above exercises: a new
/// shape needs a case.
#[test]
fn every_generic_shape_is_exercised() {
    let exercised = [
        BounceShape::UserHashTest,
        BounceShape::PlistPredicate,
        BounceShape::AssocTestfn,
    ];
    for spec in LEAVES {
        for shape in spec.generic_when {
            assert!(
                exercised.contains(shape),
                "{}: {shape:?} has no harness case",
                spec.name
            );
        }
    }
}

/// `nth`'s fast half answers exactly as its contained body wherever it
/// answers, over counts 0..=130 and every list shape in the pool.
#[test]
fn nth_fast_half_agrees_with_its_body() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let values = pool(&mut ctx, POOL);
    let counts: Vec<Value> = (-2..=130).map(Value::fixnum).collect();
    let Containment::FastOutside(fast) = NTH.containment else {
        panic!("nth has a fast half");
    };
    for &list in &values {
        for &n in counts.iter().chain(&values) {
            if let Some(v) = fast(&ctx, &[n, list, Value::NIL, Value::NIL]) {
                let body = run_leaf(&ctx, &NTH, &[n, list]);
                assert!(
                    matches!(body, Outcome::Value(b) if b.bits() == v.bits()),
                    "(nth {} ..): fast {} vs body {}",
                    print_value(&n),
                    describe(&Outcome::Value(v)),
                    describe(&body)
                );
            }
        }
    }
}
