fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=rozi.rc");
    println!("cargo:rerun-if-changed=../assets/logo.ico");
    embed_resource::compile("rozi.rc", embed_resource::NONE)
        .manifest_required()
        .expect("embed the rozi icon in rozi-desktop.exe");

    // The native event loop starts on the main thread. Match the terminal UI's
    // stack reserve so that deeply nested views can render on Windows.
    const UI_STACK_BYTES: usize = 32 * 1024 * 1024;
    let flag = if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        format!("/STACK:{UI_STACK_BYTES}")
    } else {
        format!("-Wl,--stack,{UI_STACK_BYTES}")
    };
    println!("cargo:rustc-link-arg-bin=rozi-desktop={flag}");
}
