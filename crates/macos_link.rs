//! Mark eligible builds only. Final compiler options can override Cargo's
//! profile, so the workspace rustc wrapper makes the link-time decision.
pub fn configure() {
    println!("cargo:rerun-if-changed=../../.cargo/ia2-rustc.sh");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
        && std::env::var("PROFILE").as_deref() == Ok("release")
        && std::env::var("DEBUG").as_deref() == Ok("false")
    {
        println!("cargo:rustc-env=IA2_MACOS_RELEASE=1");
    }
}
