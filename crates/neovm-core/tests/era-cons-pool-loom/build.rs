fn main() {
    println!("cargo::rustc-check-cfg=cfg(era_cons_pool_loom_harness)");
    println!("cargo::rustc-check-cfg=cfg(loom_negative_skip_frozen_recheck)");
    println!("cargo::rustc-check-cfg=cfg(loom_negative_non_atomic_budget_reserve)");
    println!("cargo::rustc-check-cfg=cfg(loom_negative_skip_budget_refund_on_freeze)");
    println!("cargo::rustc-check-cfg=cfg(loom_negative_skip_aba_generation_check)");
    println!("cargo::rustc-cfg=era_cons_pool_loom_harness");
}
