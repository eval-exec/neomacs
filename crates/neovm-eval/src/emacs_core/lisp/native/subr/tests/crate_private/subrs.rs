// W-REG R0 compile probe for the additive crate-private batch form: the
// catalog and registrar must stay crate-visible (no public SUBRS), while the
// owning crate still installs them through its own code.
use super::SubrSpec;

crate::emacs_core::subr::define_subrs! {
    crate_private,
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("wreg-crate-private-probe", |ctx| super::slice(ctx, &[]))),
}
