//! Embed the icon (res/microrzr.ico) into both executables (the tray loads it as resource
//! 1), and render the user guide for release builds.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=res/microrzr.rc");
    println!("cargo:rerun-if-changed=res/microrzr.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("res/microrzr.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        build_docs();
    }
}

/// Render docs/ to `docs` next to the executables. Needs uv, which fetches MkDocs; without
/// it the build still succeeds, and the tray's Help item is grayed out.
fn build_docs() {
    for p in ["docs", "mkdocs.yml", "examples/config.toml"] {
        println!("cargo:rerun-if-changed={p}");
    }
    // OUT_DIR is somewhere under target/release/build; how deep depends on the cargo version.
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let build = out.ancestors().find(|d| d.file_name().is_some_and(|n| n == "build"));
    let Some(site) = build.and_then(|d| d.parent()).map(|d| d.join("docs")) else { return };
    let result = Command::new("uvx")
        .args(["--from", "mkdocs", "--with-requirements", "docs/requirements.txt", "mkdocs"])
        .args(["build", "--strict", "--quiet", "--site-dir"])
        .arg(&site)
        .output();
    match result {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            println!("cargo:warning=the user guide wasn't built (mkdocs failed):");
            for line in String::from_utf8_lossy(&o.stderr).lines().filter(|l| !l.trim().is_empty()) {
                println!("cargo:warning=  {line}");
            }
        }
        Err(e) => println!("cargo:warning=the user guide wasn't built (couldn't run uvx: {e})"),
    }
}
