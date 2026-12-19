fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Unoptimized async command dispatch can exhaust the MSVC default 1 MiB
    // main stack depending on the initial stack offset. Reserve virtual space
    // for the debug CLI only. This does not change the guest VM stack limit.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var("PROFILE").as_deref() == Ok("debug")
    {
        println!("cargo:rustc-link-arg-bin=smelter=/STACK:4194304");
    }
}
