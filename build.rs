//! Embed the icon (res/microrzr.ico) into both executables; the tray loads it as resource 1.

fn main() {
    println!("cargo:rerun-if-changed=res/microrzr.rc");
    println!("cargo:rerun-if-changed=res/microrzr.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("res/microrzr.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
}
