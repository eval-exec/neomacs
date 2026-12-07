use neovm_core::emacs_core::forward::LispFwd;

fn forge<T>() -> T {
    loop {}
}

fn main() {
    let _header = LispFwd {
        ty: forge(),
        _thread_confined: Default::default(),
    };
}
