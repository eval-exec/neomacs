use super::*;
use neovm_value::error::{FlowKind, FlowResultExt};

struct StackReturnOverride(Option<bool>);

impl StackReturnOverride {
    #[doc(hidden)]
    pub fn new(enabled: bool) -> Self {
        Self(VM_STACK_RETURN_TEST_OVERRIDE.replace(Some(enabled)))
    }
}

impl Drop for StackReturnOverride {
    fn drop(&mut self) {
        VM_STACK_RETURN_TEST_OVERRIDE.set(self.0);
    }
}

fn populated_stacks(function: &ByteCodeFunction) -> InterpreterStacks {
    let mut frames = Vec::with_capacity(8);
    let ops_ptr = std::ptr::NonNull::from(function.executable_ops()).cast::<Op>();
    let constants = function.constants();
    frames.push(InterpreterFrame {
        function: InterpreterFunction::new(function),
        ops_ptr,
        constants_ptr: constants.as_ptr(),
        frame_base: 0,
        constants_len: constants.len().min(u32::MAX as usize) as u32,
        bytecode_position: 0,
        #[cfg(feature = "jit")]
        resume: InterpreterResumePoint::from_ptr(ops_ptr.as_ptr(), false),
        #[cfg(not(feature = "jit"))]
        pc_ptr: ops_ptr.as_ptr(),
        cleanup: InterpreterFrameCleanup::new(0, 0),
        caller_return: InterpreterCallerReturn::ENTRY,
        #[cfg(debug_assertions)]
        entry_lexenv: Value::NIL,
    });
    let mut suspended = Vec::with_capacity(4);
    suspended.push(SuspendedInterpreterFrameAux {
        depth: InterpreterDriverDepth::ROOT,
        state: InterpreterFrameAux::new(HandlerStack::new(), (0..16).collect()),
    });
    InterpreterStacks { frames, suspended }
}

#[test]
fn stack_return_knob_defaults_off_and_accepts_explicit_on() {
    assert!(!parse_vm_stack_return_knob(None));
    for value in ["", "off", "0", "false", "no", "invalid"] {
        assert!(!parse_vm_stack_return_knob(Some(value)), "{value}");
    }
    for value in ["1", "on", "true", "yes", " ON "] {
        assert!(parse_vm_stack_return_knob(Some(value)), "{value}");
    }
}

#[test]
fn stack_return_empties_and_reuses_both_backing_stores() {
    let function = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    for enabled in [false, true] {
        let _override = StackReturnOverride::new(enabled);
        let mut pool = InterpreterStackPool::new();
        let stacks = populated_stacks(&function);
        let frame_storage = stacks.frames.as_ptr();
        let suspended_storage = stacks.suspended.as_ptr();
        let frame_capacity = stacks.frames.capacity();
        let suspended_capacity = stacks.suspended.capacity();

        pool.give_back(stacks);
        assert_eq!(pool.free.len(), 1);
        let mut reused = pool.take();
        assert!(reused.frames.is_empty());
        assert!(reused.suspended.is_empty());
        assert_eq!(reused.frames.as_ptr(), frame_storage);
        assert_eq!(reused.suspended.as_ptr(), suspended_storage);
        assert_eq!(reused.frames.capacity(), frame_capacity);
        assert_eq!(reused.suspended.capacity(), suspended_capacity);
        assert!(pool.free.is_empty());

        let mut next = populated_stacks(&function);
        reused.frames.push(next.frames.pop().unwrap());
        reused.suspended.push(next.suspended.pop().unwrap());
        pool.give_back(reused);
        let reused = pool.take();
        assert!(reused.frames.is_empty());
        assert!(reused.suspended.is_empty());
        assert_eq!(reused.frames.as_ptr(), frame_storage);
        assert_eq!(reused.suspended.as_ptr(), suspended_storage);
    }
}

#[test]
fn stack_return_overflow_preserves_retained_stores() {
    let function = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    for enabled in [false, true] {
        let _override = StackReturnOverride::new(enabled);
        let mut pool = InterpreterStackPool::new();
        for _ in 0..InterpreterStackPool::MAX_FREE {
            pool.give_back(populated_stacks(&function));
        }
        let retained: Vec<_> = pool
            .free
            .iter()
            .map(|stacks| (stacks.frames.as_ptr(), stacks.suspended.as_ptr()))
            .collect();

        pool.give_back(populated_stacks(&function));

        assert_eq!(pool.free.len(), InterpreterStackPool::MAX_FREE);
        let after_overflow: Vec<_> = pool
            .free
            .iter()
            .map(|stacks| {
                assert!(stacks.frames.is_empty());
                assert!(stacks.suspended.is_empty());
                (stacks.frames.as_ptr(), stacks.suspended.as_ptr())
            })
            .collect();
        assert_eq!(after_overflow, retained);
        for &(frames, suspended) in retained.iter().rev() {
            let reused = pool.take();
            assert_eq!(reused.frames.as_ptr(), frames);
            assert_eq!(reused.suspended.as_ptr(), suspended);
        }
        assert!(pool.free.is_empty());
    }
}

#[test]
fn stack_return_reuses_storage_after_an_unhandled_signal() {
    crate::test_utils::init_test_tracing();
    for enabled in [false, true] {
        let _override = StackReturnOverride::new(enabled);
        let mut context = crate::emacs_core::eval::Context::new_minimal_vm_harness(
            crate::test_utils::unit_runtime(),
        );
        let mut failing = ByteCodeFunction::new(LambdaParams::simple(vec![]));
        failing.set_constants(vec![Value::symbol("vm-stack-return-undefined-function")].into());
        failing.set_ops(vec![Op::Constant(0), Op::Call(0), Op::Return]);
        failing.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
        let mut succeeding = ByteCodeFunction::new(LambdaParams::simple(vec![]));
        succeeding.set_constants(vec![Value::fixnum(42)].into());
        succeeding.set_ops(vec![Op::Constant(0), Op::Return]);
        succeeding.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));

        let mut vm = Vm::from_context(&mut context);
        #[cfg(feature = "jit")]
        vm.force_interpreter_only_for_test();
        assert!(matches!(
            vm.execute(&failing, vec![]).kinded(),
            Err(FlowKind::Signal(_))
        ));
        let returned = &vm.ctx.interpreter_stacks.free;
        assert_eq!(returned.len(), 1);
        assert!(returned[0].frames.is_empty());
        assert!(returned[0].suspended.is_empty());
        let frame_storage = returned[0].frames.as_ptr();

        assert_eq!(
            vm.execute(&succeeding, vec![])
                .expect("the next entry must reuse clean storage"),
            Value::fixnum(42)
        );
        let returned = &vm.ctx.interpreter_stacks.free;
        assert_eq!(returned.len(), 1);
        assert!(returned[0].frames.is_empty());
        assert!(returned[0].suspended.is_empty());
        assert_eq!(returned[0].frames.as_ptr(), frame_storage);
        assert!(vm.ctx.bc_buf.is_empty());
        assert!(vm.ctx.bc_frames.is_empty());
    }
}

#[test]
fn stack_pool_is_inline_thread_private_execution_storage() {
    crate::test_utils::init_test_tracing();
    static_assertions::assert_not_impl_any!(InterpreterStackPool: Send, Sync, Clone);
    static_assertions::assert_eq_size!(InterpreterStackPool, Vec<InterpreterStacks>);
    assert_eq!(
        std::mem::align_of::<InterpreterStackPool>(),
        std::mem::align_of::<Vec<InterpreterStacks>>()
    );
    // Context is repr(Rust), and test/debug configurations change its layout.
    // Pin the exact inline representation here; the shipping assembly gate
    // separately certifies the owner's pool address and entry-return route.
}

#[test]
fn stack_pools_do_not_share_cached_execution_allocations() {
    crate::test_utils::init_test_tracing();
    let function = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    let mut first =
        crate::emacs_core::eval::Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    assert_eq!(
        std::mem::size_of_val(&first.interpreter_stacks),
        std::mem::size_of::<InterpreterStackPool>(),
        "Context carries the pool inline, not a Box or World view"
    );
    first
        .interpreter_stacks
        .give_back(populated_stacks(&function));
    assert_eq!(first.interpreter_stacks.free.len(), 1);
    let first_storage = first.interpreter_stacks.take();
    assert!(first.interpreter_stacks.free.is_empty());
    let _parked_first = first.park_for_test();
    let mut second =
        crate::emacs_core::eval::Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    assert!(second.interpreter_stacks.free.is_empty());
    second
        .interpreter_stacks
        .give_back(populated_stacks(&function));
    let second_storage = second.interpreter_stacks.take();
    assert_ne!(
        first_storage.frames.as_ptr(),
        second_storage.frames.as_ptr()
    );
    assert_ne!(
        first_storage.suspended.as_ptr(),
        second_storage.suspended.as_ptr()
    );
    assert!(first_storage.frames.is_empty());
    assert!(first_storage.suspended.is_empty());
    assert!(second_storage.frames.is_empty());
    assert!(second_storage.suspended.is_empty());
}
