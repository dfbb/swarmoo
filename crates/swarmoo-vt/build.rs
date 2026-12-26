fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_libghostty_vt)");
    println!("cargo::rerun-if-env-changed=DEP_GHOSTTY_VT_HAS_LIB");
    if std::env::var("DEP_GHOSTTY_VT_HAS_LIB").as_deref() == Ok("1") {
        println!("cargo::rustc-cfg=has_libghostty_vt");
    }
}
