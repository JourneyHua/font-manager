fn main() {
    println!("cargo:rerun-if-changed=resources/app.rc");
    println!("cargo:rerun-if-changed=resources/app-icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for("resources/app.rc", ["FontManager2"], embed_resource::NONE)
            .manifest_required()
            .expect("compile application icon resource with Windows SDK");
    }
}
