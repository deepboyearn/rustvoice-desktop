fn main() {
    println!("cargo:rerun-if-env-changed=RUSTVOICE_MODEL_URL");
    println!("cargo:rerun-if-changed=assets/rustvoice.rc");
    println!("cargo:rerun-if-changed=assets/rustvoice.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/rustvoice.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("could not embed the RustVoice Desktop Windows resources");
    }
}
