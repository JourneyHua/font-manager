fn main() {
    println!("cargo:rerun-if-changed=resources/app.rc");
    println!("cargo:rerun-if-changed=resources/app-icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // GPUI loads numeric icon resource 1 for the native window and taskbar.
        embed_resource::compile_for("resources/app.rc", ["FontManager"], embed_resource::NONE)
            .manifest_required()
            .expect("compile the selected application icon with the Windows SDK");
    }
}
