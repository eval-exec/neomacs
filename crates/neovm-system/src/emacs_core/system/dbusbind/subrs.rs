//! Native Lisp declarations owned by GNU `src/dbusbind.c`'s `syms_of_dbusbind`.

std::cfg_select! {
    neomacs_have_dbus => {
        use neovm_eval::emacs_core::subr::{FixedMin1, FixedMin2, NativeFn, SubrArity, SubrSpec};

        neovm_eval::emacs_core::subr::define_subrs! {
            neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("dbus--init-bus", |ctx, a0, a1| super::connection::init_bus(ctx, &[a0, a1]), FixedMin2::One)),
            neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("dbus-get-unique-name", |_ctx, a0| { let args = &[a0][..]; super::connection::get_unique_name(args) }, FixedMin1::One)),
            neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
                "dbus-message-internal",
                NativeFn::ContextSlice(super::message::message_internal),
                SubrArity::new(3, None),
            )),
            neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("dbus--fd-open", |ctx, a0| super::fd::fd_open(ctx, &[a0]), FixedMin1::One)),
            neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("dbus--fd-close", |_ctx, a0| { let args = &[a0][..]; super::fd::fd_close(args) }, FixedMin1::One)),
            neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("dbus--registered-fds", |_ctx| { let args = &[][..]; super::fd::registered_fds(args) })),
        }

        /// The `DEFVAR`s and the `dbus-error` symbol of GNU's
        /// `syms_of_dbusbind`.  Called with the other subsystems'
        /// `register_bootstrap_vars` while the evaluator is being built, so
        /// `defvar_object::adopt` gives the nine names GNU's forwarded storage
        /// like every other C variable; a pdump-restored evaluator carries
        /// them in its image, as GNU's does.
        pub fn register_bootstrap_vars(obarray: &mut neovm_value::symbol::Obarray) {
            use neovm_value::value::{HashTableTest, Value};

            let compiled = option_env!("NEOMACS_DBUS_COMPILED_VERSION")
                .map(Value::string)
                .unwrap_or(Value::NIL);
            obarray.define_special_variable("dbus-compiled-version", compiled);
            obarray.define_special_variable("dbus-runtime-version", compiled);
            obarray.define_special_variable("dbus-message-type-invalid", Value::fixnum(0));
            obarray.define_special_variable("dbus-message-type-method-call", Value::fixnum(1));
            obarray.define_special_variable("dbus-message-type-method-return", Value::fixnum(2));
            obarray.define_special_variable("dbus-message-type-error", Value::fixnum(3));
            obarray.define_special_variable("dbus-message-type-signal", Value::fixnum(4));
            obarray.define_special_variable(
                "dbus-registered-objects-table",
                Value::hash_table(HashTableTest::Equal),
            );
            obarray.define_special_variable("dbus-debug", Value::NIL);

            neovm_value::errors::register_dbus_error(obarray);
        }
    }
    _ => {
        pub fn register_subrs(ctx: &mut neovm_eval::emacs_core::eval::Context) {
            let _ = ctx;
        }
    }
}
