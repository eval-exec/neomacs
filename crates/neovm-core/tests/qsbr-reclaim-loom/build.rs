fn main() {
    println!("cargo::rustc-check-cfg=cfg(qsbr_loom_harness)");
    println!("cargo::rustc-check-cfg=cfg(loom_negative_register_fence)");
    println!("cargo::rustc-check-cfg=cfg(loom_negative_pin_fence)");
    println!("cargo::rustc-check-cfg=cfg(loom_negative_publish_fence)");
    println!("cargo::rustc-check-cfg=cfg(loom_negative_advance_fence)");
    println!("cargo::rustc-check-cfg=cfg(loom_negative_refresh_fence)");
    println!("cargo::rustc-cfg=qsbr_loom_harness");
}
