//! Projection of the buffer's category table into GNU's wrap policy.
//!
//! The policy type and its predicates live in the edit layer; projecting one
//! binds the text layer's category machinery, so this projection lives below
//! the evaluator and edit reaches it through `EditHost::word_wrap_policy`.
//! The per-buffer cache keeps the projection (and its collection
//! dependencies) for the current category-table epoch.

use neovm_edit::buffer::Buffer;
use neovm_edit::emacs_core::word_wrap::{
    CachedWordWrapPolicy, WordWrapCategories, WordWrapMode, WordWrapPolicy,
};
use neovm_text::emacs_core::category::{
    active_category_table_for_buffer, category_bit_runs_in_table_masked,
};
use neovm_value::tagged::{collection_reads, gc};

#[cfg(test)]
std::thread_local! {
    static WORD_WRAP_POLICY_REBUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Freeze only native category data. No category-table or bool-vector Lisp
/// object may be retained by an independent row worker.
pub fn word_wrap_policy_for_buffer(buffer: &Buffer, mode: WordWrapMode) -> WordWrapPolicy {
    if mode == WordWrapMode::Whitespace {
        return WordWrapPolicy::whitespace();
    }
    let Ok(table) = active_category_table_for_buffer(Some(buffer)) else {
        return WordWrapPolicy::category_from_runs(std::iter::empty());
    };
    let table_bits = table.bits();
    let reclamation = gc::collection_observation_epoch();
    if let Some(cached) = buffer.cached_word_wrap_policy()
        && cached.matches(table_bits, reclamation)
        && cached.dependencies_unchanged_and_observe()
    {
        return cached.policy();
    }
    #[cfg(test)]
    WORD_WRAP_POLICY_REBUILDS.with(|count| count.set(count.get() + 1));
    let (runs, dependencies) =
        collection_reads::capture_for_memo(collection_reads::ReleasableMemoKind::WordWrap, || {
            category_bit_runs_in_table_masked(table, WordWrapCategories::BIT_MASK)
                .unwrap_or_default()
        });
    let policy = WordWrapPolicy::category_from_runs(runs);
    buffer.store_word_wrap_policy_cache(dependencies.map(|dependencies| {
        std::rc::Rc::new(CachedWordWrapPolicy::new(
            table_bits,
            reclamation,
            dependencies,
            policy.clone(),
        ))
    }));
    policy
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emacs_core::eval::Context;
    use neovm_edit::emacs_core::word_wrap::WordWrapDirection;
    use neovm_value::tagged::collection_reads::capture_overflow_stats;

    fn eval_ok(ctx: &mut Context, form: &str) -> neovm_value::value::Value {
        ctx.eval_str(form)
            .unwrap_or_else(|e| panic!("eval failed for `{form}`: {e:?}"))
    }

    #[test]
    fn copied_category_table_word_wrap_policy_caches_without_capture_overflow() {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        // Populate > 16,384 (MAX_READS) distinct bool-vector leaves in a copied
        // category table, reproducing the standard-category-table copy shape
        // (~19,238 distinct bool-vectors) that previously overflowed MAX_READS
        // and permanently disabled CachedWordWrapPolicy.
        eval_ok(
            &mut ctx,
            r#"(progn
                 (set-buffer (get-buffer-create "*wrap-cache-test*"))
                 (let ((ct (copy-category-table))
                       (ch 256))
                   (while (< ch 20256)
                     (set-char-table-range ct ch (make-bool-vector 128 nil))
                     (setq ch (1+ ch)))
                   (set-category-table ct)))"#,
        );

        let before = capture_overflow_stats();
        let buf_id = ctx.edit.buffers.current_buffer().expect("buf").id();
        let (first_policy, outer_reads) = {
            let buf = ctx.edit.buffers.get(buf_id).expect("buf");
            collection_reads::capture(|| word_wrap_policy_for_buffer(buf, WordWrapMode::Category))
        };
        let after = capture_overflow_stats();
        assert_eq!(
            after.read_overflows, before.read_overflows,
            "table-level word-wrap capture must not overflow MAX_READS"
        );
        let outer_reads = outer_reads.expect(
            "enclosing capture must stay coherent (table-level dependency, not 20k bool-vectors)",
        );
        let mut owner_count = 0usize;
        assert!(outer_reads.all_dependency_bits(|_| {
            owner_count += 1;
            true
        }));
        assert!(
            owner_count <= 2,
            "table-level word-wrap capture must observe at most the table + parent chain, got {owner_count}"
        );

        let buf = ctx.edit.buffers.get(buf_id).expect("buf");
        let cached_before = buf
            .cached_word_wrap_policy()
            .expect("word_wrap_policy_for_buffer must populate CachedWordWrapPolicy");
        let second_policy = word_wrap_policy_for_buffer(buf, WordWrapMode::Category);
        let cached_after = buf
            .cached_word_wrap_policy()
            .expect("cache entry must persist across warm hits");
        assert!(
            std::rc::Rc::ptr_eq(&cached_before, &cached_after),
            "second layout call must hit CachedWordWrapPolicy without rebuilding"
        );
        assert_eq!(first_policy, second_policy);
    }

    #[test]
    fn word_wrap_policy_invalidates_on_modify_category_entry_set_category_table_and_bool_vector_aset()
     {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        eval_ok(
            &mut ctx,
            r#"(progn
                 (set-buffer (get-buffer-create "*wrap-inval-test*"))
                 (let ((ct (copy-category-table)))
                   (define-category ?| "line breakable" ct)
                   (define-category ?> "not at bol" ct)
                   (define-category ?< "not at eol" ct)
                   (set-category-table ct)))"#,
        );
        let buf_id = ctx.edit.buffers.current_buffer().expect("buf").id();

        // Initially ?x has no wrap category: GNU allows wrapping before non-whitespace
        // (no ?> not-at-bol), and forbids wrapping after (no ?| line-breakable).
        let p0 = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        let opp0 = p0.opportunity('x' as u32, WordWrapDirection::Forward);
        assert!(opp0.before() && !opp0.after());
        let rc0 = ctx
            .edit
            .buffers
            .get(buf_id)
            .unwrap()
            .cached_word_wrap_policy()
            .expect("cached");

        // 1. modify-category-entry adds ?| -> invalidates cache and enables wrap after.
        eval_ok(&mut ctx, "(modify-category-entry ?x ?|)");
        let p1 = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        let opp1 = p1.opportunity('x' as u32, WordWrapDirection::Forward);
        assert!(opp1.before() && opp1.after());
        let rc1 = ctx
            .edit
            .buffers
            .get(buf_id)
            .unwrap()
            .cached_word_wrap_policy()
            .expect("cached");
        assert!(!std::rc::Rc::ptr_eq(&rc0, &rc1));

        // 2. modify-category-entry resets ?| -> invalidates and disables wrap after.
        eval_ok(&mut ctx, "(modify-category-entry ?x ?| nil t)");
        let p2 = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        let opp2 = p2.opportunity('x' as u32, WordWrapDirection::Forward);
        assert!(opp2.before() && !opp2.after());

        // Capture an enclosing layout query around a WARM cache hit so we also
        // prove transitive invalidation of enclosing `CollectionReads` certificates.
        let (_, enclosing_reads) = collection_reads::capture(|| {
            word_wrap_policy_for_buffer(
                ctx.edit.buffers.get(buf_id).unwrap(),
                WordWrapMode::Category,
            )
        });
        let enclosing_reads = enclosing_reads.expect("enclosing capture stays coherent");
        assert!(enclosing_reads.unchanged());

        // 3. Direct in-place bool-vector mutation `(aset (char-category-set ?x) ?| t)`
        //    must invalidate BOTH `CachedWordWrapPolicy` AND `enclosing_reads`.
        eval_ok(&mut ctx, "(aset (char-category-set ?x) ?| t)");
        assert!(
            !enclosing_reads.unchanged(),
            "in-place bool-vector aset must invalidate enclosing layout CollectionReads"
        );
        let p3 = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        let opp3 = p3.opportunity('x' as u32, WordWrapDirection::Forward);
        assert!(
            opp3.before() && opp3.after(),
            "in-place bool-vector aset must invalidate CachedWordWrapPolicy"
        );

        // 4. Switching category table via `(set-category-table ...)` must invalidate.
        eval_ok(&mut ctx, "(set-category-table (make-category-table))");
        let p4 = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        let opp4 = p4.opportunity('x' as u32, WordWrapDirection::Forward);
        assert!(
            opp4.before() && !opp4.after(),
            "set-category-table must invalidate CachedWordWrapPolicy"
        );
    }

    #[test]
    fn heap_layout_stats_exposes_collection_reads_overflow_counters() {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        let entry = eval_ok(
            &mut ctx,
            "(let ((cr (cdr (assq 'collection-reads (neomacs--heap-layout-stats)))))
               (list (integerp (cdr (assq 'read-overflows cr)))
                     (integerp (cdr (assq 'depth-overflows cr)))
                     (integerp (cdr (assq 'journal-overflows cr)))
                     (integerp (cdr (assq 'foreign-rejections cr)))
                     (integerp (cdr (assq 'coherence-rejections cr)))
                     (integerp (cdr (assq 'total-overflows cr)))))",
        );
        assert_eq!(
            crate::emacs_core::print::print_value(&entry).as_lisp_text(),
            "(t t t t t t)",
            "neomacs--heap-layout-stats must expose integer collection-reads rejection counters"
        );
    }

    #[cfg(target_os = "linux")]
    fn measure_user_instructions<F: FnOnce()>(f: F) -> Option<u64> {
        #[repr(C)]
        struct PerfEventAttr {
            type_: u32,
            size: u32,
            config: u64,
            sample_period_or_freq: u64,
            sample_type: u64,
            read_format: u64,
            flags: u64,
            wakeup: u32,
            bp_type: u32,
            ext1: u64,
            ext2: u64,
            branch_sample_type: u64,
            sample_regs_user: u64,
            sample_stack_user: u32,
            clockid: i32,
            sample_regs_intr: u64,
            aux_watermark: u32,
            sample_max_stack: u16,
            reserved2: u16,
            aux_sample_size: u32,
            reserved3: u32,
            sig_data: u64,
            config3: u64,
        }
        const PERF_TYPE_HARDWARE: u32 = 0;
        const PERF_COUNT_HW_INSTRUCTIONS: u64 = 1;
        // disabled=1 | exclude_kernel=1<<5 | exclude_hv=1<<6
        const FLAGS: u64 = 1 | (1 << 5) | (1 << 6);
        const PERF_EVENT_IOC_ENABLE: libc::c_ulong = 0x2400;
        const PERF_EVENT_IOC_DISABLE: libc::c_ulong = 0x2401;
        const PERF_EVENT_IOC_RESET: libc::c_ulong = 0x2403;

        // SAFETY: `PerfEventAttr` is a plain-old-data `#[repr(C)]` struct of
        // integer fields where all-zero bits are a valid representation.
        let mut attr: PerfEventAttr = unsafe { std::mem::zeroed() };
        attr.type_ = PERF_TYPE_HARDWARE;
        attr.size = std::mem::size_of::<PerfEventAttr>() as u32;
        attr.config = PERF_COUNT_HW_INSTRUCTIONS;
        attr.flags = FLAGS;
        // SAFETY: `attr` is initialized with `attr.size == size_of::<PerfEventAttr>()`
        // and lives across the `SYS_perf_event_open` syscall for the current thread.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_perf_event_open,
                &attr as *const PerfEventAttr,
                0i32,
                -1i32,
                -1i32,
                0usize,
            )
        } as i32;
        if fd < 0 {
            return None;
        }
        // SAFETY: `fd >= 0` is a valid perf_event file descriptor opened above.
        unsafe {
            libc::ioctl(fd, PERF_EVENT_IOC_RESET, 0);
            libc::ioctl(fd, PERF_EVENT_IOC_ENABLE, 0);
        }
        f();
        let mut count: u64 = 0;
        // SAFETY: `fd` is open and `&mut count` points to `size_of::<u64>()`
        // writable bytes for `libc::read`, followed unconditionally by `close`.
        unsafe {
            libc::ioctl(fd, PERF_EVENT_IOC_DISABLE, 0);
            let n = libc::read(
                fd,
                (&mut count as *mut u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            );
            libc::close(fd);
            if n == std::mem::size_of::<u64>() as isize {
                Some(count)
            } else {
                None
            }
        }
    }

    #[test]
    fn copied_category_table_warm_word_wrap_policy_is_o1_with_zero_rebuilds() {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        eval_ok(
            &mut ctx,
            r#"(progn
                 (set-buffer (get-buffer-create "*wrap-ir-plain*"))
                 (set-category-table (make-category-table)))"#,
        );
        let plain_buf_id = ctx.edit.buffers.current_buffer().expect("plain buf").id();

        eval_ok(
            &mut ctx,
            r#"(progn
                 (set-buffer (get-buffer-create "*wrap-ir-copied*"))
                 (let ((ct (copy-category-table))
                       (ch 256))
                   (define-category ?| "line breakable" ct)
                   (while (< ch 20256)
                     (set-char-table-range ct ch (make-bool-vector 128 nil))
                     (setq ch (1+ ch)))
                   (set-category-table ct)
                   (modify-category-entry ?x ?|)))"#,
        );
        let copied_buf_id = ctx.edit.buffers.current_buffer().expect("copied buf").id();
        let plain_buf = ctx.edit.buffers.get(plain_buf_id).expect("plain buf");
        let copied_buf = ctx.edit.buffers.get(copied_buf_id).expect("copied buf");

        // Warm both buffers once to populate their table-level caches.
        let _ = word_wrap_policy_for_buffer(plain_buf, WordWrapMode::Category);
        let _ = word_wrap_policy_for_buffer(copied_buf, WordWrapMode::Category);
        let plain_rc = plain_buf.cached_word_wrap_policy().expect("plain cached");
        let copied_rc = copied_buf.cached_word_wrap_policy().expect("copied cached");

        // Deterministic CI gate (runs on every platform and runner without
        // requiring perf_event_open): 200 warm calls must perform 0 rebuilds
        // and preserve the exact cached Rc.
        let rebuilds_before = WORD_WRAP_POLICY_REBUILDS.with(std::cell::Cell::get);
        let overflows_before = capture_overflow_stats().read_overflows;
        for _ in 0..200 {
            std::hint::black_box(word_wrap_policy_for_buffer(
                plain_buf,
                WordWrapMode::Category,
            ));
            std::hint::black_box(word_wrap_policy_for_buffer(
                copied_buf,
                WordWrapMode::Category,
            ));
        }
        assert_eq!(
            WORD_WRAP_POLICY_REBUILDS.with(std::cell::Cell::get),
            rebuilds_before,
            "warm copied-category-table calls must perform 0 policy rebuilds"
        );
        assert_eq!(
            capture_overflow_stats().read_overflows,
            overflows_before,
            "warm copied-category-table calls must not overflow MAX_READS"
        );
        assert!(std::rc::Rc::ptr_eq(
            &plain_rc,
            &plain_buf.cached_word_wrap_policy().expect("plain cached")
        ));
        assert!(std::rc::Rc::ptr_eq(
            &copied_rc,
            &copied_buf.cached_word_wrap_policy().expect("copied cached")
        ));

        // Optional hardware instruction-count gate on Linux: when explicitly
        // requested via NEOMACS_REQUIRE_PERF_COUNTER=1, fail loudly if
        // perf_event_open is unavailable instead of silently passing.
        #[cfg(target_os = "linux")]
        {
            let require_perf = std::env::var("NEOMACS_REQUIRE_PERF_COUNTER")
                .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
            let plain_ir = measure_user_instructions(|| {
                for _ in 0..200 {
                    std::hint::black_box(word_wrap_policy_for_buffer(
                        plain_buf,
                        WordWrapMode::Category,
                    ));
                }
            });
            let copied_ir = measure_user_instructions(|| {
                for _ in 0..200 {
                    std::hint::black_box(word_wrap_policy_for_buffer(
                        copied_buf,
                        WordWrapMode::Category,
                    ));
                }
            });
            match (plain_ir, copied_ir) {
                (Some(plain_ir), Some(copied_ir)) => {
                    let per_call = copied_ir / 200;
                    assert!(
                        per_call < 20_000 && copied_ir <= plain_ir.saturating_mul(2) + 50_000,
                        "warm copied-category-table word_wrap_policy_for_buffer must match plain-table O(1): \
                         copied_ir={copied_ir} ({per_call} Ir/call), plain_ir={plain_ir}"
                    );
                }
                _ if require_perf => {
                    panic!(
                        "NEOMACS_REQUIRE_PERF_COUNTER=1 set, but perf_event_open was unavailable \
                         (plain_ir={plain_ir:?}, copied_ir={copied_ir:?})"
                    );
                }
                _ => {}
            }
        }
    }

    #[test]
    fn warm_enclosing_certificate_invalidates_on_existing_ascii_and_non_ascii_modify_category_entry()
     {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        eval_ok(
            &mut ctx,
            r#"(progn
                 (set-buffer (get-buffer-create "*wrap-f2-existing*"))
                 (let ((ct (copy-category-table)))
                   (define-category ?| "line breakable" ct)
                   (define-category ?> "not at bol" ct)
                   ;; Pre-populate both the ASCII sub-table and the non-ASCII
                   ;; sub-table chain for #x3042 before capturing.
                   (modify-category-entry ?x ?> ct)
                   (modify-category-entry #x3042 ?> ct)
                   (set-category-table ct)))"#,
        );
        let buf_id = ctx.edit.buffers.current_buffer().expect("buf").id();
        let _ = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );

        // 1. ASCII char whose ASCII sub-table already exists.
        let (_, enclosing_ascii) = collection_reads::capture(|| {
            word_wrap_policy_for_buffer(
                ctx.edit.buffers.get(buf_id).unwrap(),
                WordWrapMode::Category,
            )
        });
        let enclosing_ascii = enclosing_ascii.expect("enclosing capture stays coherent");
        assert!(enclosing_ascii.unchanged());
        eval_ok(&mut ctx, "(modify-category-entry ?x ?|)");
        assert!(
            !enclosing_ascii.unchanged(),
            "F2: modify-category-entry on existing ASCII sub-table must invalidate enclosing certificate"
        );

        // Warm again, then 2. non-ASCII char written a second time (existing sub-tables).
        let _ = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        let (_, enclosing_non_ascii) = collection_reads::capture(|| {
            word_wrap_policy_for_buffer(
                ctx.edit.buffers.get(buf_id).unwrap(),
                WordWrapMode::Category,
            )
        });
        let enclosing_non_ascii = enclosing_non_ascii.expect("enclosing capture stays coherent");
        assert!(enclosing_non_ascii.unchanged());
        eval_ok(&mut ctx, "(modify-category-entry #x3042 ?|)");
        assert!(
            !enclosing_non_ascii.unchanged(),
            "F2: second modify-category-entry on non-ASCII char must invalidate enclosing certificate"
        );
    }

    #[test]
    fn aliased_sub_char_table_write_through_second_table_invalidates_enclosing_reads() {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        let literal = eval_ok(
            &mut ctx,
            r#"(progn
                 (set-buffer (get-buffer-create "*wrap-f1-alias*"))
                 (let* ((base (make-category-table))
                        (_ (define-category ?| "line breakable" base))
                        (def (char-table-range base nil))
                        (ex0 (char-table-extra-slot base 0))
                        (ex1 (char-table-extra-slot base 1))
                        (sub-elems (make-list 16 def))
                        (top-rest (make-list 63 def)))
                   (format "(let ((parsed '(#1=#^^[1 0 %s] #^[%S nil category-table nil #1# %s %S %S] #^[%S nil category-table nil #1# %s %S %S]))) (setq wrap-f1-t1 (nth 1 parsed) wrap-f1-t2 (nth 2 parsed)) (set-category-table wrap-f1-t1))"
                           (mapconcat (lambda (x) (prin1-to-string x)) sub-elems " ")
                           def
                           (mapconcat (lambda (x) (prin1-to-string x)) top-rest " ")
                           ex0 ex1
                           def
                           (mapconcat (lambda (x) (prin1-to-string x)) top-rest " ")
                           ex0 ex1)))"#,
        );
        let literal_str = literal.as_utf8_str().expect("literal string").to_owned();
        eval_ok(&mut ctx, &literal_str);
        let buf_id = ctx.edit.buffers.current_buffer().expect("buf").id();
        // Warm cache on t1.
        let p0 = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        assert!(!p0.opportunity(0x3042, WordWrapDirection::Forward).after());

        // Capture enclosing layout certificate around a WARM policy read of t1.
        let (_, enclosing) = collection_reads::capture(|| {
            word_wrap_policy_for_buffer(
                ctx.edit.buffers.get(buf_id).unwrap(),
                WordWrapMode::Category,
            )
        });
        let enclosing = enclosing.expect("enclosing capture stays coherent");
        assert!(enclosing.unchanged());

        // Mutate the aliased sub-char-table through t2!
        eval_ok(&mut ctx, "(modify-category-entry #x3042 ?| wrap-f1-t2)");
        assert!(
            !enclosing.unchanged(),
            "F1: mutating a sub-char-table aliased with t1 via t2 must invalidate t1's enclosing certificate"
        );
        let p1 = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        assert!(
            p1.opportunity(0x3042, WordWrapDirection::Forward).after(),
            "F1: t1 policy must observe #x3042 ?| written through aliased t2"
        );
    }

    #[test]
    fn unrelated_char_table_and_bool_vector_writes_do_not_rebuild_word_wrap_policy() {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        eval_ok(
            &mut ctx,
            r#"(progn
                 (set-buffer (get-buffer-create "*wrap-f4-f5*"))
                 (let ((ct (copy-category-table)))
                   (define-category ?| "line breakable" ct)
                   (modify-category-entry ?x ?| ct)
                   (set-category-table ct)))"#,
        );
        let buf_id = ctx.edit.buffers.current_buffer().expect("buf").id();
        let _ = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        let rc_before = ctx
            .edit
            .buffers
            .get(buf_id)
            .unwrap()
            .cached_word_wrap_policy()
            .expect("cached");
        let (_, enclosing) = collection_reads::capture(|| {
            word_wrap_policy_for_buffer(
                ctx.edit.buffers.get(buf_id).unwrap(),
                WordWrapMode::Category,
            )
        });
        let enclosing = enclosing.expect("enclosing capture stays coherent");

        // F4: unrelated char-table allocation + ascii-cache write.
        eval_ok(
            &mut ctx,
            r#"(let ((u (make-char-table 'foo)))
                 (aset u ?a 'unrelated))"#,
        );
        let uniprop_like = eval_ok(&mut ctx, "(make-char-table 'char-code-property-table)");
        neovm_value::chartab::set_char_table_ascii(uniprop_like, neovm_value::value::Value::T);

        // F5: unrelated bool-vector writes (like ansi-color basic-faces / bool-vector-intersection).
        eval_ok(
            &mut ctx,
            r#"(let ((a (make-bool-vector 128 nil))
                     (b (make-bool-vector 128 t))
                     (dest (make-bool-vector 128 nil)))
                 (aset a 5 t)
                 (bool-vector-intersection a b dest))"#,
        );

        assert!(
            enclosing.unchanged(),
            "F4/F5: unrelated char-table and bool-vector writes must not invalidate enclosing layout certificate"
        );
        let rebuilds_before = WORD_WRAP_POLICY_REBUILDS.with(std::cell::Cell::get);
        let _ = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        assert_eq!(
            WORD_WRAP_POLICY_REBUILDS.with(std::cell::Cell::get),
            rebuilds_before,
            "F4/F5: unrelated char-table and bool-vector writes must cause 0 word-wrap policy rebuilds"
        );
        let rc_after = ctx
            .edit
            .buffers
            .get(buf_id)
            .unwrap()
            .cached_word_wrap_policy()
            .expect("cached");
        assert!(
            std::rc::Rc::ptr_eq(&rc_before, &rc_after),
            "F4/F5: unrelated char-table and bool-vector writes must preserve cached policy Rc"
        );
    }

    #[test]
    fn deep_category_table_parent_chain_past_64_levels_is_preserved() {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        eval_ok(
            &mut ctx,
            r#"(progn
                 (set-buffer (get-buffer-create "*wrap-f9-parents*"))
                 (let ((root (make-category-table))
                       (cur nil)
                       (i 0))
                   (define-category ?| "line breakable" root)
                   (modify-category-entry ?x ?| root)
                   (setq cur root)
                   (while (< i 70)
                     (let ((child (make-category-table)))
                       (set-char-table-range child nil nil)
                       (set-char-table-range child t nil)
                       (set-char-table-parent child cur)
                       (setq cur child)
                       (setq i (1+ i))))
                   (set-category-table cur)))"#,
        );
        let buf_id = ctx.edit.buffers.current_buffer().expect("buf").id();
        let policy = word_wrap_policy_for_buffer(
            ctx.edit.buffers.get(buf_id).unwrap(),
            WordWrapMode::Category,
        );
        assert!(
            policy
                .opportunity('x' as u32, WordWrapDirection::Forward)
                .after(),
            "F9: category inheritance across > 64 parent levels must not be silently truncated"
        );
    }
}
